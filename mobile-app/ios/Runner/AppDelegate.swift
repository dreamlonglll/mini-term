import Flutter
import UIKit

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
  private static let nativeChannelName = "com.miniterm.mini_term_mobile/native"
  private static let compressSizeThreshold: Int64 = 2 * 1024 * 1024

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  func didInitializeImplicitFlutterEngine(_ engineBridge: FlutterImplicitEngineBridge) {
    GeneratedPluginRegistrant.register(with: engineBridge.pluginRegistry)
    let channel = FlutterMethodChannel(
      name: Self.nativeChannelName,
      binaryMessenger: engineBridge.applicationRegistrar.messenger()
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
