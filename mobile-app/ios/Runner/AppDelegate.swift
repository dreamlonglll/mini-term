import CommonCrypto
import Flutter
import Network
import UIKit

/// 统一承载 iOS 深链冷/热启动分发与 `NWPathMonitor` 网络感知（兼容 SceneDelegate 与 AppDelegate）。
final class NativeEventHub: NSObject, FlutterStreamHandler {
  static let shared = NativeEventHub()

  private var pendingInitialLink: String?
  private var eventSink: FlutterEventSink?
  private var pathMonitor: NWPathMonitor?
  private let monitorQueue = DispatchQueue(label: "com.miniterm.mini_term_mobile.network")
  private var lastOnline: Bool = true
  private var hasReportedNetwork: Bool = false
  private var lastTransport: String = "unknown"

  private override init() {
    super.init()
  }

  func handleIncomingUrl(_ url: URL) {
    guard let scheme = url.scheme?.lowercased(),
          scheme == "miniterm" || scheme == "http" || scheme == "https" else {
      return
    }
    let raw = url.absoluteString
    DispatchQueue.main.async { [weak self] in
      guard let self else { return }
      if let sink = self.eventSink {
        sink(["type": "deepLink", "url": raw])
      } else {
        self.pendingInitialLink = raw
      }
    }
  }

  func consumeInitialLink() -> String? {
    let link = pendingInitialLink
    pendingInitialLink = nil
    return link
  }

  func currentOnline() -> Bool {
    return lastOnline
  }

  func onListen(withArguments arguments: Any?, eventSink events: @escaping FlutterEventSink) -> FlutterError? {
    self.eventSink = events
    startNetworkMonitor()
    return nil
  }

  func onCancel(withArguments arguments: Any?) -> FlutterError? {
    stopNetworkMonitor()
    self.eventSink = nil
    return nil
  }

  private func startNetworkMonitor() {
    stopNetworkMonitor()
    hasReportedNetwork = false
    let monitor = NWPathMonitor()
    monitor.pathUpdateHandler = { [weak self] path in
      guard let self else { return }
      let online = path.status == .satisfied
      let transport: String
      if !online {
        transport = "none"
      } else if path.usesInterfaceType(.wifi) {
        transport = "wifi"
      } else if path.usesInterfaceType(.cellular) {
        transport = "cellular"
      } else if path.usesInterfaceType(.wiredEthernet) {
        transport = "ethernet"
      } else {
        transport = "other"
      }

      DispatchQueue.main.async {
        let switched = self.hasReportedNetwork && self.lastOnline && online && self.lastTransport != transport
        let changed = !self.hasReportedNetwork || self.lastOnline != online || switched
        self.hasReportedNetwork = true
        self.lastOnline = online
        self.lastTransport = transport
        if changed, let sink = self.eventSink {
          sink([
            "type": "network",
            "online": online,
            "switched": switched,
            "transport": transport,
          ])
        }
      }
    }
    monitor.start(queue: monitorQueue)
    pathMonitor = monitor
  }

  private func stopNetworkMonitor() {
    pathMonitor?.cancel()
    pathMonitor = nil
  }
}

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
  private static let nativeChannelName = "com.miniterm.mini_term_mobile/native"
  private static let eventChannelName = "com.miniterm.mini_term_mobile/events"
  private static let compressSizeThreshold: Int64 = 2 * 1024 * 1024

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    if let url = launchOptions?[.url] as? URL {
      NativeEventHub.shared.handleIncomingUrl(url)
    }
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  override func application(
    _ app: UIApplication,
    open url: URL,
    options: [UIApplication.OpenURLOptionsKey: Any] = [:]
  ) -> Bool {
    NativeEventHub.shared.handleIncomingUrl(url)
    return true
  }

  override func application(
    _ application: UIApplication,
    continue userActivity: NSUserActivity,
    restorationHandler: @escaping ([UIUserActivityRestoring]?) -> Void
  ) -> Bool {
    if userActivity.activityType == NSUserActivityTypeBrowsingWeb,
       let url = userActivity.webpageURL {
      NativeEventHub.shared.handleIncomingUrl(url)
      return true
    }
    return super.application(
      application,
      continue: userActivity,
      restorationHandler: restorationHandler
    )
  }

  func didInitializeImplicitFlutterEngine(_ engineBridge: FlutterImplicitEngineBridge) {
    GeneratedPluginRegistrant.register(with: engineBridge.pluginRegistry)
    let messenger = engineBridge.applicationRegistrar.messenger()

    let eventChannel = FlutterEventChannel(
      name: Self.eventChannelName,
      binaryMessenger: messenger
    )
    eventChannel.setStreamHandler(NativeEventHub.shared)

    let channel = FlutterMethodChannel(
      name: Self.nativeChannelName,
      binaryMessenger: messenger
    )
    channel.setMethodCallHandler { call, result in
      switch call.method {
      case "openUrl":
        guard
          let args = call.arguments as? [String: Any],
          let rawUrl = args["url"] as? String,
          let url = URL(string: rawUrl),
          let scheme = url.scheme?.lowercased(),
          scheme == "http" || scheme == "https" || scheme == "mailto"
        else {
          result(false)
          return
        }
        UIApplication.shared.open(url, options: [:]) { success in
          result(success)
        }
      case "getInitialLink":
        result(NativeEventHub.shared.consumeInitialLink())
      case "getNetworkOnline":
        result(NativeEventHub.shared.currentOnline())
      case "getAppInfo":
        result(Self.readAppInfo())
      case "sha256File":
        guard
          let args = call.arguments as? [String: Any],
          let path = args["path"] as? String,
          !path.isEmpty
        else {
          result(nil)
          return
        }
        DispatchQueue.global(qos: .utility).async {
          let digest = Self.computeSha256File(path: path)
          DispatchQueue.main.async {
            result(digest)
          }
        }
      case "canRequestPackageInstalls":
        result(false)
      case "openInstallPermissionSettings":
        result(false)
      case "installApk":
        result([
          "status": "unsupported",
          "message": "In-app APK install is only supported on Android",
        ])
      case "compressImage":
        guard
          let args = call.arguments as? [String: Any],
          let inputPath = args["inputPath"] as? String,
          let outputPath = args["outputPath"] as? String
        else {
          result(false)
          return
        }
        let maxLongEdge = CGFloat((args["maxLongEdge"] as? Int) ?? 2048)
        let quality = CGFloat((args["quality"] as? Int) ?? 85) / 100.0
        DispatchQueue.global(qos: .userInitiated).async {
          let ok = Self.compressImageIfNeeded(
            inputPath: inputPath,
            outputPath: outputPath,
            maxLongEdge: maxLongEdge,
            quality: quality
          )
          DispatchQueue.main.async {
            result(ok)
          }
        }
      default:
        result(FlutterMethodNotImplemented)
      }
    }
  }

  private static func readAppInfo() -> [String: Any] {
    let info = Bundle.main.infoDictionary
    let versionName = (info?["CFBundleShortVersionString"] as? String) ?? "1.0.0"
    let versionCodeStr = (info?["CFBundleVersion"] as? String) ?? "1"
    let versionCode = Int(versionCodeStr) ?? 1
    let bundleId = Bundle.main.bundleIdentifier ?? "com.miniterm.mini-term-mobile"
    let cachesUrl = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
    let updatesDir = cachesUrl?.appendingPathComponent("updates", isDirectory: true).path ?? ""
    return [
      "platform": "ios",
      "versionName": versionName,
      "versionCode": versionCode,
      "packageName": bundleId,
      "supportedAbis": ["arm64"],
      "updatesDir": updatesDir,
      "canInstallApk": false,
    ]
  }

  private static func computeSha256File(path: String) -> String? {
    guard let stream = InputStream(fileAtPath: path) else { return nil }
    stream.open()
    defer { stream.close() }

    var context = CC_SHA256_CTX()
    CC_SHA256_Init(&context)
    var buffer = [UInt8](repeating: 0, count: 64 * 1024)
    while stream.hasBytesAvailable {
      let readCount = stream.read(&buffer, maxLength: buffer.count)
      if readCount < 0 {
        return nil
      }
      if readCount == 0 {
        break
      }
      _ = buffer.withUnsafeBytes { ptr in
        CC_SHA256_Update(&context, ptr.baseAddress, CC_LONG(readCount))
      }
    }
    var digest = [UInt8](repeating: 0, count: Int(CC_SHA256_DIGEST_LENGTH))
    CC_SHA256_Final(&digest, &context)
    return digest.map { String(format: "%02x", $0) }.joined()
  }

  private static func compressImageIfNeeded(
    inputPath: String,
    outputPath: String,
    maxLongEdge: CGFloat,
    quality: CGFloat
  ) -> Bool {
    let fm = FileManager.default
    guard
      let attrs = try? fm.attributesOfItem(atPath: inputPath),
      let origSize = attrs[.size] as? Int64,
      origSize > 0,
      let image = UIImage(contentsOfFile: inputPath)
    else {
      return false
    }

    let pixelW = image.size.width * image.scale
    let pixelH = image.size.height * image.scale
    let longEdge = max(pixelW, pixelH)
    if longEdge <= maxLongEdge && origSize <= compressSizeThreshold {
      return false
    }

    let targetSize: CGSize
    if longEdge > maxLongEdge {
      let scale = maxLongEdge / longEdge
      targetSize = CGSize(
        width: max(1, (pixelW * scale).rounded()),
        height: max(1, (pixelH * scale).rounded())
      )
    } else {
      targetSize = CGSize(width: max(1, pixelW.rounded()), height: max(1, pixelH.rounded()))
    }

    let format = UIGraphicsImageRendererFormat()
    format.scale = 1.0
    format.opaque = true
    let renderer = UIGraphicsImageRenderer(size: targetSize, format: format)
    let rendered = renderer.image { ctx in
      UIColor.white.setFill()
      ctx.fill(CGRect(origin: .zero, size: targetSize))
      image.draw(in: CGRect(origin: .zero, size: targetSize))
    }

    let clampedQuality = min(max(quality, 0.5), 0.95)
    guard let jpeg = rendered.jpegData(compressionQuality: clampedQuality) else {
      return false
    }
    if Int64(jpeg.count) >= origSize {
      return false
    }

    let outUrl = URL(fileURLWithPath: outputPath)
    do {
      try fm.createDirectory(at: outUrl.deletingLastPathComponent(), withIntermediateDirectories: true)
      try jpeg.write(to: outUrl, options: .atomic)
      return true
    } catch {
      try? fm.removeItem(at: outUrl)
      return false
    }
  }
}
