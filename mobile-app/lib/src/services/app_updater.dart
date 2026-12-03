import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter/foundation.dart';

import 'native_bridge.dart';

/// 移动端独立发布 tag 前缀（与桌面端 `v*` Release 解耦）。
const String mobileReleaseTagPrefix = 'mobile-v';

/// 官方 GitHub 仓库（与桌面端 `update_check.rs` 保持一致）。
const String defaultGitHubRepo = 'dreamlonglll/mini-term';

/// 官方 GitHub Releases API 入口。
const String defaultGitHubReleasesApiUrl =
    'https://api.github.com/repos/$defaultGitHubRepo/releases';

/// 仅调试构建允许通过 `--dart-define=MT_UPDATE_API_URL=...` 指向本地 mock 服务做端到端测试；
/// 正式包（`!kDebugMode`）强制忽略，防止被环境变量或构建参数篡改官方检查源。
const String _rawDebugUpdateApiUrl = String.fromEnvironment(
  'MT_UPDATE_API_URL',
  defaultValue: '',
);

/// 返回当前生效的 Releases API 基地址。
String resolveReleasesApiUrl({String? overrideUrl}) {
  if (overrideUrl != null && overrideUrl.trim().isNotEmpty) {
    return overrideUrl.trim();
  }
  if (kDebugMode && _rawDebugUpdateApiUrl.trim().isNotEmpty) {
    return _rawDebugUpdateApiUrl.trim();
  }
  return defaultGitHubReleasesApiUrl;
}

/// 单个 GitHub Release 资产（APK 或 `SHA256SUMS.txt`）。
class MobileReleaseAsset {
  const MobileReleaseAsset({
    required this.name,
    required this.size,
    required this.downloadUrl,
    this.sha256,
  });

  final String name;
  final int size;
  final String downloadUrl;

  /// 来自官方 GitHub REST API `digest` 字段的小写 64 位 SHA-256；缺失时回退官方 `SHA256SUMS.txt`。
  final String? sha256;
}

/// 一条移动端独立 Release（`mobile-v*`）。
class MobileReleaseInfo {
  const MobileReleaseInfo({
    required this.tag,
    required this.version,
    required this.htmlUrl,
    required this.publishedAt,
    required this.body,
    required this.prerelease,
    required this.assets,
  });

  /// 原始 GitHub tag，例如 `mobile-v1.0.1`。
  final String tag;

  /// 剥离 `mobile-v` 前缀后的 SemVer 版本号，例如 `1.0.1` 或 `1.1.0-beta.1`。
  final String version;
  final String htmlUrl;
  final String publishedAt;
  final String body;
  final bool prerelease;
  final List<MobileReleaseAsset> assets;

  MobileReleaseAsset? findAsset(String name) {
    for (final a in assets) {
      if (a.name == name) return a;
    }
    return null;
  }
}

/// 更新检查 / 下载 / 校验 / 安装错误分类。
enum UpdateErrorKind {
  network,
  http,
  noRelease,
  assetMissing,
  checksumUnavailable,
  invalidTemplate,
  stalled,
  tooLarge,
  integrity,
  io,
  permissionDenied,
  invalidApk,
  packageMismatch,
  launchFailed,
  unsupportedPlatform,
}

class UpdateError {
  const UpdateError(
    this.kind, {
    this.statusCode,
    this.detail,
  });

  final UpdateErrorKind kind;
  final int? statusCode;
  final String? detail;
}

/// 应用内更新状态机阶段。
sealed class UpdateStage {
  const UpdateStage();

  bool get isBusy =>
      this is UpdateStageChecking ||
      this is UpdateStageFetchingChecksum ||
      this is UpdateStageDownloading ||
      this is UpdateStageVerifying;
}

final class UpdateStageIdle extends UpdateStage {
  const UpdateStageIdle();
}

final class UpdateStageChecking extends UpdateStage {
  const UpdateStageChecking();
}

final class UpdateStageUpToDate extends UpdateStage {
  const UpdateStageUpToDate({required this.checkedAt});

  final DateTime checkedAt;
}

final class UpdateStageAvailable extends UpdateStage {
  const UpdateStageAvailable({
    required this.release,
    required this.matchedAsset,
  });

  final MobileReleaseInfo release;
  final MobileReleaseAsset? matchedAsset;
}

final class UpdateStageFetchingChecksum extends UpdateStage {
  const UpdateStageFetchingChecksum({
    required this.release,
    required this.asset,
  });

  final MobileReleaseInfo release;
  final MobileReleaseAsset asset;
}

final class UpdateStageDownloading extends UpdateStage {
  const UpdateStageDownloading({
    required this.release,
    required this.asset,
    required this.received,
    required this.total,
  });

  final MobileReleaseInfo release;
  final MobileReleaseAsset asset;
  final int received;
  final int total;

  int get percent {
    if (total <= 0) return 0;
    final clamped = received.clamp(0, total);
    return ((clamped * 100) ~/ total).clamp(0, 100);
  }
}

final class UpdateStageVerifying extends UpdateStage {
  const UpdateStageVerifying({
    required this.release,
    required this.asset,
  });

  final MobileReleaseInfo release;
  final MobileReleaseAsset asset;
}

final class UpdateStageReady extends UpdateStage {
  const UpdateStageReady({
    required this.release,
    required this.asset,
    required this.filePath,
    required this.needsInstallPermission,
  });

  final MobileReleaseInfo release;
  final MobileReleaseAsset asset;
  final String filePath;
  final bool needsInstallPermission;
}

final class UpdateStageFailed extends UpdateStage {
  const UpdateStageFailed({
    required this.error,
    this.release,
    this.asset,
  });

  final UpdateError error;
  final MobileReleaseInfo? release;
  final MobileReleaseAsset? asset;
}

/// 剥离 `mobile-v` 前缀得到纯版本号；非移动端独立 tag（如桌面端 `v1.14.14`）返回 `null`。
String? extractMobileVersion(String rawTag) {
  final trimmed = rawTag.trim();
  if (trimmed.length <= mobileReleaseTagPrefix.length) return null;
  if (!trimmed.toLowerCase().startsWith(mobileReleaseTagPrefix)) return null;
  final version = trimmed.substring(mobileReleaseTagPrefix.length).trim();
  if (version.isEmpty) return null;
  // 首字符必须是数字，避免把 `mobile-vfoo` 误判成合法版本
  final first = version.codeUnitAt(0);
  if (first < 0x30 || first > 0x39) return null;
  return version;
}

/// 版本号去掉 `+build` 后若含 `-` 预发布段则视为预发布版。
bool isPrereleaseVersion(String version) {
  final stripped = _stripVersionPrefix(version).split('+').first;
  return stripped.contains('-');
}

String _stripVersionPrefix(String raw) {
  var s = raw.trim();
  if (s.toLowerCase().startsWith(mobileReleaseTagPrefix)) {
    s = s.substring(mobileReleaseTagPrefix.length);
  } else if (s.startsWith('v') || s.startsWith('V')) {
    s = s.substring(1);
  }
  return s.trim();
}

/// SemVer §11.4 比较（与桌面端 `crates/mt-app/src/update_check.rs::compare_versions` 口径一致）。
int compareSemver(String a, String b) {
  (List<int>, String?) parse(String raw) {
    final clean = _stripVersionPrefix(raw).split('+').first;
    final dashIdx = clean.indexOf('-');
    final String core;
    final String? pre;
    if (dashIdx >= 0) {
      core = clean.substring(0, dashIdx);
      final tail = clean.substring(dashIdx + 1);
      pre = tail.isEmpty ? null : tail;
    } else {
      core = clean;
      pre = null;
    }
    final nums = core.split('.').map((seg) {
      final digits = RegExp(r'^\d+').firstMatch(seg)?.group(0);
      return digits == null ? 0 : (int.tryParse(digits) ?? 0);
    }).toList(growable: false);
    return (nums, pre);
  }

  final (aNums, aPre) = parse(a);
  final (bNums, bPre) = parse(b);
  final len = aNums.length > bNums.length ? aNums.length : bNums.length;
  for (var i = 0; i < len; i++) {
    final l = i < aNums.length ? aNums[i] : 0;
    final r = i < bNums.length ? bNums[i] : 0;
    if (l != r) return l.compareTo(r);
  }
  if (aPre == null && bPre == null) return 0;
  if (aPre == null && bPre != null) return 1;
  if (aPre != null && bPre == null) return -1;
  return _comparePrerelease(aPre!, bPre!);
}

int _comparePrerelease(String a, String b) {
  final aIds = a.split('.');
  final bIds = b.split('.');
  final len = aIds.length > bIds.length ? aIds.length : bIds.length;
  for (var i = 0; i < len; i++) {
    if (i >= aIds.length) return -1;
    if (i >= bIds.length) return 1;
    final l = aIds[i];
    final r = bIds[i];
    final ln = int.tryParse(l);
    final rn = int.tryParse(r);
    int cmp;
    if (ln != null && rn != null) {
      cmp = ln.compareTo(rn);
    } else if (ln != null && rn == null) {
      cmp = -1;
    } else if (ln == null && rn != null) {
      cmp = 1;
    } else {
      cmp = l.compareTo(r);
    }
    if (cmp != 0) return cmp;
  }
  return 0;
}

/// 解析 GitHub API 资产上的 `digest` 字段（`"sha256:<64 hex>"`）。
String? parseSha256Digest(String? raw) {
  if (raw == null) return null;
  final trimmed = raw.trim();
  String? hex;
  if (trimmed.startsWith('sha256:') || trimmed.startsWith('SHA256:')) {
    hex = trimmed.substring(7);
  }
  if (hex == null || hex.length != 64) return null;
  if (!RegExp(r'^[0-9a-fA-F]{64}$').hasMatch(hex)) return null;
  return hex.toLowerCase();
}

/// 解析官方 `SHA256SUMS.txt` 中某资产名对应的 64 位小写 SHA-256。
String? parseSha256Sums(String text, String assetName) {
  for (final rawLine in const LineSplitter().convert(text)) {
    final line = rawLine.trim();
    if (line.isEmpty || line.startsWith('#')) continue;
    final wsMatch = RegExp(r'\s+').firstMatch(line);
    if (wsMatch == null) continue;
    final hash = line.substring(0, wsMatch.start);
    if (hash.length != 64 || !RegExp(r'^[0-9a-fA-F]{64}$').hasMatch(hash)) {
      continue;
    }
    var name = line.substring(wsMatch.end).trimLeft();
    if (name.startsWith('*')) name = name.substring(1);
    if (name.startsWith('./')) name = name.substring(2);
    if (name == assetName) {
      return hash.toLowerCase();
    }
  }
  return null;
}

/// 解析 GitHub `/releases` JSON 数组，仅保留非 draft 且 tag 为 `mobile-v*` 的移动端发布。
List<MobileReleaseInfo> parseMobileReleasesJson(dynamic decoded) {
  if (decoded is! List) return const [];
  final result = <MobileReleaseInfo>[];
  for (final item in decoded) {
    if (item is! Map) continue;
    if (item['draft'] == true) continue;
    final rawTag = item['tag_name'] is String ? item['tag_name'] as String : '';
    final version = extractMobileVersion(rawTag);
    if (version == null) continue;
    final htmlUrl = item['html_url'] is String ? item['html_url'] as String : '';
    final publishedAt =
        item['published_at'] is String ? item['published_at'] as String : '';
    final body = item['body'] is String ? item['body'] as String : '';
    final prerelease =
        item['prerelease'] == true || isPrereleaseVersion(version);
    final rawAssets = item['assets'];
    final assets = <MobileReleaseAsset>[];
    if (rawAssets is List) {
      for (final a in rawAssets) {
        if (a is! Map) continue;
        final name = a['name'] is String ? (a['name'] as String).trim() : '';
        final url = a['browser_download_url'] is String
            ? (a['browser_download_url'] as String).trim()
            : '';
        final sizeRaw = a['size'];
        final size = sizeRaw is int ? sizeRaw : 0;
        if (name.isEmpty || url.isEmpty || size <= 0) continue;
        final digest =
            a['digest'] is String ? parseSha256Digest(a['digest'] as String) : null;
        assets.add(
          MobileReleaseAsset(
            name: name,
            size: size,
            downloadUrl: url,
            sha256: digest,
          ),
        );
      }
    }
    result.add(
      MobileReleaseInfo(
        tag: rawTag.trim(),
        version: version,
        htmlUrl: htmlUrl,
        publishedAt: publishedAt,
        body: body,
        prerelease: prerelease,
        assets: assets,
      ),
    );
  }
  return result;
}

/// 按更新频道（正式版 / 预发布）选出最高版本；若当前已运行预发布版本也允许看到更新的预发布与正式版。
MobileReleaseInfo? pickLatestMobileRelease(
  List<MobileReleaseInfo> releases, {
  required String currentVersion,
  required bool includePrerelease,
}) {
  final allowPre = includePrerelease || isPrereleaseVersion(currentVersion);
  MobileReleaseInfo? best;
  for (final rel in releases) {
    if (!allowPre && rel.prerelease) continue;
    if (best == null || compareSemver(rel.version, best.version) > 0) {
      best = rel;
    }
  }
  return best;
}

/// 按设备 ABI 优先序匹配当前 Android 设备应下载的 APK 资产：
/// 1. 精确 ABI 包 `Mini-Term-Mobile_<ver>_android-<abi>.apk`（兼容简写 `arm64`/`x64`）
/// 2. 通用包 `Mini-Term-Mobile_<ver>_android-universal.apk`
/// 3. 兜底：若 Release 中仅含唯一一个不含其它 ABI 冲突标记的 `.apk` 资产，也允许命中。
MobileReleaseAsset? selectAndroidApkAsset(
  MobileReleaseInfo release,
  List<String> supportedAbis,
) {
  final v = release.version;
  final normalizedAbis = supportedAbis
      .map((a) => a.trim().toLowerCase())
      .where((a) => a.isNotEmpty)
      .toList(growable: false);

  for (final abi in normalizedAbis) {
    final candidates = <String>[
      'Mini-Term-Mobile_${v}_android-$abi.apk',
      if (abi == 'arm64-v8a') 'Mini-Term-Mobile_${v}_android-arm64.apk',
      if (abi == 'x86_64') 'Mini-Term-Mobile_${v}_android-x64.apk',
      if (abi == 'armeabi-v7a') 'Mini-Term-Mobile_${v}_android-armv7.apk',
    ];
    for (final wanted in candidates) {
      final found = release.findAsset(wanted);
      if (found != null) return found;
    }
  }

  final universal =
      release.findAsset('Mini-Term-Mobile_${v}_android-universal.apk');
  if (universal != null) return universal;

  // 兜底：单 APK 资产且不带与本机冲突的 ABI 后缀
  final apks = release.assets
      .where((a) => a.name.toLowerCase().endsWith('.apk'))
      .toList(growable: false);
  if (apks.length == 1) {
    final lower = apks.first.name.toLowerCase();
    const knownAbis = ['arm64-v8a', 'armeabi-v7a', 'x86_64', 'x86'];
    final declaredAbi =
        knownAbis.where((abi) => lower.contains(abi)).firstOrNull;
    if (declaredAbi == null ||
        normalizedAbis.isEmpty ||
        normalizedAbis.contains(declaredAbi)) {
      return apks.first;
    }
  }
  return null;
}

/// 校验自定义镜像模板是否合法：`http(s)://` 开头、无空白、包含 `{asset}` 或 `{url}`。
bool isValidDownloadTemplate(String template) {
  final trimmed = template.trim();
  if (!(trimmed.startsWith('https://') || trimmed.startsWith('http://'))) {
    return false;
  }
  if (RegExp(r'\s').hasMatch(trimmed)) return false;
  return trimmed.contains('{asset}') || trimmed.contains('{url}');
}

/// 根据可选镜像模板解析安装包下载地址（期望 SHA-256 绝不经此函数，始终直连官方）。
String? resolveAssetDownloadUrl({
  String? template,
  required String tag,
  required MobileReleaseAsset asset,
}) {
  final custom = template?.trim() ?? '';
  if (custom.isEmpty) return asset.downloadUrl;
  if (!isValidDownloadTemplate(custom)) return null;
  return custom
      .replaceAll('{url}', asset.downloadUrl)
      .replaceAll('{tag}', tag)
      .replaceAll('{asset}', asset.name);
}

/// 校验单个文件名段安全（防路径穿越）。
bool isSafeFilename(String name) {
  if (name.isEmpty || name == '.' || name == '..') return false;
  if (name.contains('/') || name.contains('\\') || name.contains('\x00')) {
    return false;
  }
  for (final code in name.codeUnits) {
    if (code < 0x20 || code == 0x7f) return false;
  }
  return true;
}

/// 把版本号转成安全的缓存子目录名。
String? sanitizeVersionDir(String version) {
  final cleaned = version.trim().replaceAll(RegExp(r'[^0-9A-Za-z.\-_+]'), '');
  return isSafeFilename(cleaned) ? cleaned : null;
}

/// 格式化 ISO 日期为 `YYYY/M/D`。
String formatReleaseDate(String iso) {
  final date = iso.split('T').first;
  final parts = date.split('-');
  if (parts.length == 3 && parts[0].length == 4) {
    final m = int.tryParse(parts[1]);
    final d = int.tryParse(parts[2]);
    if (m != null && d != null) {
      return '${parts[0]}/$m/$d';
    }
  }
  return iso;
}

/// 格式化字节数为人类可读大小。
String formatByteSize(int bytes) {
  if (bytes <= 0) return '0 B';
  const kb = 1024.0;
  const mb = 1024.0 * 1024.0;
  if (bytes >= mb) {
    return '${(bytes / mb).toStringAsFixed(1)} MB';
  }
  if (bytes >= kb) {
    return '${(bytes / kb).toStringAsFixed(0)} KB';
  }
  return '$bytes B';
}

/// 清理更新缓存目录中不大于当前版本的旧安装包目录与残留 `.part-*` 临时文件。
Future<void> cleanupStaleUpdateFiles(
  Directory updatesDir,
  String currentVersion,
) async {
  try {
    if (!await updatesDir.exists()) return;
    await for (final entity in updatesDir.list(followLinks: false)) {
      final name = entity.uri.pathSegments
          .where((s) => s.isNotEmpty)
          .lastOrNull;
      if (name == null || name.isEmpty) continue;
      if (name.startsWith('.part-')) {
        try {
          if (entity is File) await entity.delete();
        } catch (_) {}
        continue;
      }
      if (entity is Directory && compareSemver(name, currentVersion) <= 0) {
        try {
          await entity.delete(recursive: true);
        } catch (_) {}
      }
    }
  } catch (_) {
    // 清理失败容忍，留待下次启动重试
  }
}

/// 计算文件 SHA-256：优先走原生硬件加速，无插件测试环境自动回退 `package:crypto` 流式实现。
Future<String?> computeFileSha256(
  String path, {
  Future<String?> Function(String path)? nativeHasher,
}) async {
  final hasher = nativeHasher ?? NativeBridge.sha256File;
  final nativeDigest = await hasher(path);
  if (nativeDigest != null && nativeDigest.length == 64) {
    return nativeDigest.toLowerCase();
  }
  try {
    final file = File(path);
    if (!await file.exists()) return null;
    final digest = await sha256.bind(file.openRead()).first;
    return digest.toString().toLowerCase();
  } catch (_) {
    return null;
  }
}

class CheckUpdateResult {
  const CheckUpdateResult({
    this.latestRelease,
    this.matchedAsset,
    this.error,
  });

  final MobileReleaseInfo? latestRelease;
  final MobileReleaseAsset? matchedAsset;
  final UpdateError? error;

  bool get hasUpdate => latestRelease != null && error == null;
}

/// 应用内在线更新服务：负责查 GitHub `mobile-v*` Releases、官方 SHA-256 校验、流式下载与缓存复用。
class AppUpdaterService {
  AppUpdaterService({
    String? releasesApiUrl,
    HttpClient Function()? httpClientFactory,
    this.sha256FileOverride,
    this.connectTimeout = const Duration(seconds: 15),
    this.stallTimeout = const Duration(seconds: 45),
    this.maxPages = 3,
  })  : _releasesApiUrlOverride = releasesApiUrl,
        _httpClientFactory = httpClientFactory ?? HttpClient.new;

  static const int _maxSha256SumsBytes = 1024 * 1024;
  static const int _perPage = 50;
  static int _partSeq = 0;

  final String? _releasesApiUrlOverride;
  final HttpClient Function() _httpClientFactory;
  final Future<String?> Function(String path)? sha256FileOverride;
  final Duration connectTimeout;
  final Duration stallTimeout;
  final int maxPages;

  /// 检查最新 `mobile-v*` 版本。最多翻 `maxPages` 页，避免桌面端高频发版挤出移动端 Release。
  Future<CheckUpdateResult> checkForUpdates({
    required String currentVersion,
    required bool includePrerelease,
    required List<String> supportedAbis,
    required bool canInstallApk,
  }) async {
    final baseUrl = resolveReleasesApiUrl(overrideUrl: _releasesApiUrlOverride);
    final client = _httpClientFactory()..connectionTimeout = connectTimeout;
    try {
      final allMobileReleases = <MobileReleaseInfo>[];
      var foundAnyPage = false;

      for (var page = 1; page <= maxPages; page++) {
        final uri = _buildReleasesPageUri(baseUrl, page: page);
        final req = await client.getUrl(uri).timeout(connectTimeout);
        req.headers.set(HttpHeaders.userAgentHeader, 'mini-term-mobile');
        req.headers.set(HttpHeaders.acceptHeader, 'application/vnd.github+json');
        final resp = await req.close().timeout(connectTimeout);
        if (resp.statusCode == 404) {
          return const CheckUpdateResult(
            error: UpdateError(UpdateErrorKind.noRelease),
          );
        }
        if (resp.statusCode < 200 || resp.statusCode >= 300) {
          return CheckUpdateResult(
            error: UpdateError(
              UpdateErrorKind.http,
              statusCode: resp.statusCode,
            ),
          );
        }
        final bodyText = await _readResponseText(resp, maxBytes: 4 * 1024 * 1024);
        final decoded = jsonDecode(bodyText);
        if (decoded is! List) break;
        foundAnyPage = true;
        final mobileOnPage = parseMobileReleasesJson(decoded);
        allMobileReleases.addAll(mobileOnPage);

        // 如果已经在这一页找到了满足频道条件的版本，或本页不足 per_page 说明没有下一页
        final candidate = pickLatestMobileRelease(
          allMobileReleases,
          currentVersion: currentVersion,
          includePrerelease: includePrerelease,
        );
        if (candidate != null || decoded.length < _perPage) {
          break;
        }
      }

      if (!foundAnyPage) {
        return const CheckUpdateResult(
          error: UpdateError(UpdateErrorKind.noRelease),
        );
      }

      final latest = pickLatestMobileRelease(
        allMobileReleases,
        currentVersion: currentVersion,
        includePrerelease: includePrerelease,
      );
      if (latest == null || compareSemver(latest.version, currentVersion) <= 0) {
        return const CheckUpdateResult();
      }
      final matched = canInstallApk
          ? selectAndroidApkAsset(latest, supportedAbis)
          : null;
      return CheckUpdateResult(
        latestRelease: latest,
        matchedAsset: matched,
      );
    } on TimeoutException {
      return const CheckUpdateResult(
        error: UpdateError(UpdateErrorKind.stalled),
      );
    } on SocketException catch (e) {
      return CheckUpdateResult(
        error: UpdateError(UpdateErrorKind.network, detail: e.message),
      );
    } on HandshakeException catch (e) {
      return CheckUpdateResult(
        error: UpdateError(UpdateErrorKind.network, detail: e.message),
      );
    } on HttpException catch (e) {
      return CheckUpdateResult(
        error: UpdateError(UpdateErrorKind.network, detail: e.message),
      );
    } on FormatException catch (e) {
      return CheckUpdateResult(
        error: UpdateError(UpdateErrorKind.network, detail: e.message),
      );
    } catch (e) {
      return CheckUpdateResult(
        error: UpdateError(UpdateErrorKind.network, detail: e.toString()),
      );
    } finally {
      client.close(force: true);
    }
  }

  /// 下载并强制校验安装包：
  /// 1. 获取官方 SHA-256（优先 API `digest`，否则直连官方 `SHA256SUMS.txt`，绝不走用户镜像，拿不到直接拒绝）
  /// 2. 命中本地有效缓存时二次验算通过直接复用
  /// 3. 流式下载到 `.part-*` 临时文件，按百分比变化汇报进度，可即时取消
  /// 4. 重读磁盘文件核对精确字节数与 SHA-256，校验通过后原子落位
  Future<({String? filePath, UpdateError? error, bool cancelled})> downloadApk({
    required MobileReleaseInfo release,
    required MobileReleaseAsset asset,
    required String updatesDirPath,
    String? downloadTemplate,
    required void Function(UpdateStage stage) onStage,
    required bool Function() isCancelled,
  }) async {
    final verDirName = sanitizeVersionDir(release.version);
    if (verDirName == null || !isSafeFilename(asset.name)) {
      return (
        filePath: null,
        error: const UpdateError(UpdateErrorKind.io, detail: 'Unsafe target path'),
        cancelled: false,
      );
    }
    if (updatesDirPath.trim().isEmpty) {
      return (
        filePath: null,
        error: const UpdateError(UpdateErrorKind.io, detail: 'Updates directory unavailable'),
        cancelled: false,
      );
    }

    final updatesRoot = Directory(updatesDirPath);
    final versionDir = Directory('${updatesRoot.path}${Platform.pathSeparator}$verDirName');
    final finalFile = File('${versionDir.path}${Platform.pathSeparator}${asset.name}');
    try {
      await versionDir.create(recursive: true);
    } catch (e) {
      return (
        filePath: null,
        error: UpdateError(UpdateErrorKind.io, detail: e.toString()),
        cancelled: false,
      );
    }

    // Step 1: 解析官方期望 SHA-256（Fail-Closed）
    String? expectedSha256 = asset.sha256;
    if (expectedSha256 == null) {
      final sumsAsset = release.findAsset('SHA256SUMS.txt');
      if (sumsAsset == null) {
        return (
          filePath: null,
          error: const UpdateError(UpdateErrorKind.checksumUnavailable),
          cancelled: false,
        );
      }
      if (isCancelled()) {
        return (filePath: null, error: null, cancelled: true);
      }
      onStage(UpdateStageFetchingChecksum(release: release, asset: asset));
      final sumRes = await _fetchSha256FromSums(
        sumsAsset.downloadUrl,
        asset.name,
        isCancelled: isCancelled,
      );
      if (sumRes.cancelled) {
        return (filePath: null, error: null, cancelled: true);
      }
      if (sumRes.error != null) {
        return (filePath: null, error: sumRes.error, cancelled: false);
      }
      expectedSha256 = sumRes.sha256;
    }
    if (expectedSha256 == null) {
      return (
        filePath: null,
        error: const UpdateError(UpdateErrorKind.checksumUnavailable),
        cancelled: false,
      );
    }

    // Step 2: 尝试复用本地已校验缓存
    if (await finalFile.exists()) {
      if (isCancelled()) {
        return (filePath: null, error: null, cancelled: true);
      }
      onStage(UpdateStageVerifying(release: release, asset: asset));
      final cachedSize = await finalFile.length();
      final cachedSha = await computeFileSha256(
        finalFile.path,
        nativeHasher: sha256FileOverride,
      );
      if (cachedSize == asset.size && cachedSha == expectedSha256) {
        return (filePath: finalFile.path, error: null, cancelled: false);
      }
      try {
        await finalFile.delete();
      } catch (_) {}
    }

    // Step 3: 解析下载地址（允许走用户配置的镜像模板）
    final downloadUrl = resolveAssetDownloadUrl(
      template: downloadTemplate,
      tag: release.tag,
      asset: asset,
    );
    if (downloadUrl == null) {
      return (
        filePath: null,
        error: const UpdateError(UpdateErrorKind.invalidTemplate),
        cancelled: false,
      );
    }

    if (isCancelled()) {
      return (filePath: null, error: null, cancelled: true);
    }
    onStage(
      UpdateStageDownloading(
        release: release,
        asset: asset,
        received: 0,
        total: asset.size,
      ),
    );

    _partSeq += 1;
    final partFile = File(
      '${updatesRoot.path}${Platform.pathSeparator}.part-${DateTime.now().millisecondsSinceEpoch}-$_partSeq.apk',
    );
    final client = _httpClientFactory()..connectionTimeout = connectTimeout;
    IOSink? sink;
    try {
      final uri = Uri.parse(downloadUrl);
      final req = await client.getUrl(uri).timeout(connectTimeout);
      req.headers.set(HttpHeaders.userAgentHeader, 'mini-term-mobile');
      final resp = await req.close().timeout(connectTimeout);
      if (resp.statusCode < 200 || resp.statusCode >= 300) {
        return (
          filePath: null,
          error: UpdateError(UpdateErrorKind.http, statusCode: resp.statusCode),
          cancelled: false,
        );
      }
      if (resp.contentLength > 0 && resp.contentLength > asset.size) {
        return (
          filePath: null,
          error: const UpdateError(UpdateErrorKind.tooLarge),
          cancelled: false,
        );
      }

      final fileSink = partFile.openWrite();
      sink = fileSink;
      var received = 0;
      var lastReportedPercent = 0;

      await for (final chunk in resp.timeout(stallTimeout)) {
        if (isCancelled()) {
          await fileSink.close();
          sink = null;
          await _safeDelete(partFile);
          return (filePath: null, error: null, cancelled: true);
        }
        received += chunk.length;
        if (received > asset.size) {
          await fileSink.close();
          sink = null;
          await _safeDelete(partFile);
          return (
            filePath: null,
            error: const UpdateError(UpdateErrorKind.tooLarge),
            cancelled: false,
          );
        }
        fileSink.add(chunk);
        final nextStage = UpdateStageDownloading(
          release: release,
          asset: asset,
          received: received,
          total: asset.size,
        );
        final pct = nextStage.percent;
        if (pct != lastReportedPercent) {
          lastReportedPercent = pct;
          onStage(nextStage);
        }
      }

      await fileSink.flush();
      await fileSink.close();
      sink = null;

      if (isCancelled()) {
        await _safeDelete(partFile);
        return (filePath: null, error: null, cancelled: true);
      }

      if (received != asset.size) {
        await _safeDelete(partFile);
        return (
          filePath: null,
          error: UpdateError(
            UpdateErrorKind.network,
            detail: 'Incomplete download: $received of ${asset.size} bytes',
          ),
          cancelled: false,
        );
      }

      // Step 4: 最终重读磁盘文件核对 SHA-256 与字节数
      onStage(UpdateStageVerifying(release: release, asset: asset));
      final actualSize = await partFile.length();
      final actualSha = await computeFileSha256(
        partFile.path,
        nativeHasher: sha256FileOverride,
      );
      if (isCancelled()) {
        await _safeDelete(partFile);
        return (filePath: null, error: null, cancelled: true);
      }
      if (actualSize != asset.size || actualSha != expectedSha256) {
        await _safeDelete(partFile);
        return (
          filePath: null,
          error: const UpdateError(UpdateErrorKind.integrity),
          cancelled: false,
        );
      }

      // Step 5: 原子落位到最终缓存路径
      if (await finalFile.exists()) {
        await _safeDelete(finalFile);
      }
      await partFile.rename(finalFile.path);
      return (filePath: finalFile.path, error: null, cancelled: false);
    } on TimeoutException {
      await _closeAndDelete(sink, partFile);
      return (
        filePath: null,
        error: const UpdateError(UpdateErrorKind.stalled),
        cancelled: false,
      );
    } on SocketException catch (e) {
      await _closeAndDelete(sink, partFile);
      return (
        filePath: null,
        error: UpdateError(UpdateErrorKind.network, detail: e.message),
        cancelled: false,
      );
    } on HandshakeException catch (e) {
      await _closeAndDelete(sink, partFile);
      return (
        filePath: null,
        error: UpdateError(UpdateErrorKind.network, detail: e.message),
        cancelled: false,
      );
    } on HttpException catch (e) {
      await _closeAndDelete(sink, partFile);
      return (
        filePath: null,
        error: UpdateError(UpdateErrorKind.network, detail: e.message),
        cancelled: false,
      );
    } on FileSystemException catch (e) {
      await _closeAndDelete(sink, partFile);
      return (
        filePath: null,
        error: UpdateError(UpdateErrorKind.io, detail: e.message),
        cancelled: false,
      );
    } catch (e) {
      await _closeAndDelete(sink, partFile);
      return (
        filePath: null,
        error: UpdateError(UpdateErrorKind.network, detail: e.toString()),
        cancelled: false,
      );
    } finally {
      client.close(force: true);
    }
  }

  Future<({String? sha256, UpdateError? error, bool cancelled})>
      _fetchSha256FromSums(
    String url,
    String assetName, {
    required bool Function() isCancelled,
  }) async {
    final client = _httpClientFactory()..connectionTimeout = connectTimeout;
    try {
      final req = await client.getUrl(Uri.parse(url)).timeout(connectTimeout);
      req.headers.set(HttpHeaders.userAgentHeader, 'mini-term-mobile');
      final resp = await req.close().timeout(connectTimeout);
      if (isCancelled()) {
        return (sha256: null, error: null, cancelled: true);
      }
      if (resp.statusCode < 200 || resp.statusCode >= 300) {
        return (
          sha256: null,
          error: UpdateError(UpdateErrorKind.http, statusCode: resp.statusCode),
          cancelled: false,
        );
      }
      if (resp.contentLength > _maxSha256SumsBytes) {
        return (
          sha256: null,
          error: const UpdateError(UpdateErrorKind.tooLarge),
          cancelled: false,
        );
      }
      final text =
          await _readResponseText(resp, maxBytes: _maxSha256SumsBytes);
      if (isCancelled()) {
        return (sha256: null, error: null, cancelled: true);
      }
      final parsed = parseSha256Sums(text, assetName);
      if (parsed == null) {
        return (
          sha256: null,
          error: const UpdateError(UpdateErrorKind.checksumUnavailable),
          cancelled: false,
        );
      }
      return (sha256: parsed, error: null, cancelled: false);
    } on TimeoutException {
      return (
        sha256: null,
        error: const UpdateError(UpdateErrorKind.stalled),
        cancelled: false,
      );
    } on _ResponseTooLargeException {
      return (
        sha256: null,
        error: const UpdateError(UpdateErrorKind.tooLarge),
        cancelled: false,
      );
    } catch (e) {
      return (
        sha256: null,
        error: UpdateError(UpdateErrorKind.network, detail: e.toString()),
        cancelled: false,
      );
    } finally {
      client.close(force: true);
    }
  }

  Uri _buildReleasesPageUri(String baseUrl, {required int page}) {
    final parsed = Uri.parse(baseUrl);
    final query = Map<String, String>.from(parsed.queryParameters);
    query['per_page'] = '$_perPage';
    query['page'] = '$page';
    return parsed.replace(queryParameters: query);
  }

  Future<String> _readResponseText(
    HttpClientResponse resp, {
    required int maxBytes,
  }) async {
    final bytes = <int>[];
    await for (final chunk in resp.timeout(stallTimeout)) {
      if (bytes.length + chunk.length > maxBytes) {
        throw const _ResponseTooLargeException();
      }
      bytes.addAll(chunk);
    }
    return utf8.decode(bytes);
  }

  Future<void> _closeAndDelete(IOSink? sink, File file) async {
    try {
      await sink?.close();
    } catch (_) {}
    await _safeDelete(file);
  }

  Future<void> _safeDelete(File file) async {
    try {
      if (await file.exists()) {
        await file.delete();
      }
    } catch (_) {}
  }
}

class _ResponseTooLargeException implements Exception {
  const _ResponseTooLargeException();
}
