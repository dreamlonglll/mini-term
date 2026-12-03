import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mini_term_mobile/src/i18n/app_strings.dart';
import 'package:mini_term_mobile/src/services/app_updater.dart';
import 'package:mini_term_mobile/src/ui/widgets/update_sheet.dart';

void main() {
  group('mobile-v* version & release parsing', () {
    test('extractMobileVersion accepts only mobile-v<semver> tags', () {
      expect(extractMobileVersion('mobile-v1.0.0'), '1.0.0');
      expect(extractMobileVersion('MOBILE-V1.2.3-beta.2'), '1.2.3-beta.2');
      expect(extractMobileVersion('v1.14.14'), isNull);
      expect(extractMobileVersion('1.0.0'), isNull);
      expect(extractMobileVersion('mobile-v'), isNull);
      expect(extractMobileVersion('mobile-vnext'), isNull);
    });

    test('compareSemver follows SemVer 2.0 precedence', () {
      expect(compareSemver('1.0.1', '1.0.0'), greaterThan(0));
      expect(compareSemver('1.10.0', '1.2.9'), greaterThan(0));
      expect(compareSemver('1.0.0', '1.0.0-beta.1'), greaterThan(0));
      expect(compareSemver('1.0.0-beta.2', '1.0.0-beta.10'), lessThan(0));
      expect(compareSemver('1.0.0-beta.10', '1.0.0-rc.1'), lessThan(0));
      expect(compareSemver('1.0.0+1', '1.0.0+99'), 0);
      expect(compareSemver('mobile-v1.2.0', 'v1.2.0'), 0);
    });

    test('parseMobileReleasesJson ignores desktop v* and draft releases', () {
      final parsed = parseMobileReleasesJson([
        {
          'tag_name': 'v1.14.14',
          'draft': false,
          'prerelease': false,
          'html_url': 'https://github.com/dreamlonglll/mini-term/releases/tag/v1.14.14',
          'published_at': '2026-12-03T00:00:00Z',
          'body': 'desktop release',
          'assets': [],
        },
        {
          'tag_name': 'mobile-v1.0.2',
          'draft': true,
          'prerelease': false,
          'html_url': 'https://github.com/dreamlonglll/mini-term/releases/tag/mobile-v1.0.2',
          'published_at': '2026-12-03T00:00:00Z',
          'body': 'draft',
          'assets': [],
        },
        {
          'tag_name': 'mobile-v1.0.1',
          'draft': false,
          'prerelease': false,
          'html_url': 'https://github.com/dreamlonglll/mini-term/releases/tag/mobile-v1.0.1',
          'published_at': '2026-12-03T08:00:00Z',
          'body': '## Changes\n- In-app update',
          'assets': [
            {
              'name': 'Mini-Term-Mobile_1.0.1_android-arm64-v8a.apk',
              'size': 1024,
              'browser_download_url': 'https://example.com/a.apk',
              'digest': 'sha256:${'a' * 64}',
            },
          ],
        },
      ]);

      expect(parsed.length, 1);
      expect(parsed.first.tag, 'mobile-v1.0.1');
      expect(parsed.first.version, '1.0.1');
      expect(parsed.first.assets.first.sha256, 'a' * 64);
    });

    test('pickLatestMobileRelease respects stable vs prerelease channel', () {
      final releases = [
        const MobileReleaseInfo(
          tag: 'mobile-v1.0.1',
          version: '1.0.1',
          htmlUrl: '',
          publishedAt: '',
          body: '',
          prerelease: false,
          assets: [],
        ),
        const MobileReleaseInfo(
          tag: 'mobile-v1.1.0-beta.1',
          version: '1.1.0-beta.1',
          htmlUrl: '',
          publishedAt: '',
          body: '',
          prerelease: true,
          assets: [],
        ),
      ];

      expect(
        pickLatestMobileRelease(
          releases,
          currentVersion: '1.0.0',
          includePrerelease: false,
        )?.version,
        '1.0.1',
      );
      expect(
        pickLatestMobileRelease(
          releases,
          currentVersion: '1.0.0',
          includePrerelease: true,
        )?.version,
        '1.1.0-beta.1',
      );
      // 当前本身运行预发布版本时，即便开关未开也能看到更新的预发布与正式版
      expect(
        pickLatestMobileRelease(
          releases,
          currentVersion: '1.1.0-alpha.1',
          includePrerelease: false,
        )?.version,
        '1.1.0-beta.1',
      );
    });

    test('selectAndroidApkAsset matches preferred ABI then falls back to universal', () {
      const release = MobileReleaseInfo(
        tag: 'mobile-v1.0.1',
        version: '1.0.1',
        htmlUrl: '',
        publishedAt: '',
        body: '',
        prerelease: false,
        assets: [
          MobileReleaseAsset(
            name: 'Mini-Term-Mobile_1.0.1_android-arm64-v8a.apk',
            size: 100,
            downloadUrl: 'https://example.com/arm64.apk',
          ),
          MobileReleaseAsset(
            name: 'Mini-Term-Mobile_1.0.1_android-x86_64.apk',
            size: 100,
            downloadUrl: 'https://example.com/x64.apk',
          ),
          MobileReleaseAsset(
            name: 'Mini-Term-Mobile_1.0.1_android-universal.apk',
            size: 200,
            downloadUrl: 'https://example.com/universal.apk',
          ),
        ],
      );

      expect(
        selectAndroidApkAsset(release, ['x86_64', 'arm64-v8a'])?.name,
        'Mini-Term-Mobile_1.0.1_android-x86_64.apk',
      );
      expect(
        selectAndroidApkAsset(release, ['arm64-v8a', 'armeabi-v7a'])?.name,
        'Mini-Term-Mobile_1.0.1_android-arm64-v8a.apk',
      );
      expect(
        selectAndroidApkAsset(release, ['armeabi-v7a'])?.name,
        'Mini-Term-Mobile_1.0.1_android-universal.apk',
      );
    });

    test('parseSha256Sums, template validation & markdown sanitization', () {
      final hashA = 'a' * 64;
      final hashB = 'b' * 64;
      final sums = '''
# comment
$hashA  Mini-Term-Mobile_1.0.1_android-arm64-v8a.apk
$hashB *./Mini-Term-Mobile_1.0.1_android-x86_64.apk
''';
      expect(
        parseSha256Sums(sums, 'Mini-Term-Mobile_1.0.1_android-arm64-v8a.apk'),
        hashA,
      );
      expect(
        parseSha256Sums(sums, 'Mini-Term-Mobile_1.0.1_android-x86_64.apk'),
        hashB,
      );
      expect(parseSha256Sums(sums, 'missing.apk'), isNull);

      expect(isValidDownloadTemplate('https://mirror.example.com/{url}'), isTrue);
      expect(
        isValidDownloadTemplate('https://mirror.example.com/{tag}/{asset}'),
        isTrue,
      );
      expect(isValidDownloadTemplate('ftp://mirror.example.com/{asset}'), isFalse);
      expect(isValidDownloadTemplate('https://mirror.example.com/no-placeholder'), isFalse);
      expect(isValidDownloadTemplate('https://mirror.example.com/has space/{asset}'), isFalse);

      expect(
        sanitizeReleaseNotesMarkdown('Hello ![banner](https://evil.test/x.png) world ![](https://a.test/1.png)'),
        'Hello [banner] world ',
      );
    });

    test('cleanupStaleUpdateFiles removes <= current version dirs and .part files', () async {
      final tmp = await Directory.systemTemp.createTemp('mt_upd_clean_');
      addTearDown(() => tmp.delete(recursive: true));

      final oldDir = await Directory('${tmp.path}${Platform.pathSeparator}1.0.0').create();
      final curDir = await Directory('${tmp.path}${Platform.pathSeparator}1.0.1').create();
      final newerDir = await Directory('${tmp.path}${Platform.pathSeparator}1.0.2').create();
      final partFile = await File('${tmp.path}${Platform.pathSeparator}.part-123.apk')
          .writeAsString('partial');

      await cleanupStaleUpdateFiles(tmp, '1.0.1');

      expect(await oldDir.exists(), isFalse);
      expect(await curDir.exists(), isFalse);
      expect(await partFile.exists(), isFalse);
      expect(await newerDir.exists(), isTrue);
    });

    test('AppStrings localizes all UpdateErrorKind values in zh and en', () {
      for (final lang in AppLang.values) {
        final s = AppStrings(lang);
        for (final kind in UpdateErrorKind.values) {
          final text = s.updateErrorText(UpdateError(kind, statusCode: 503));
          expect(text.trim(), isNotEmpty);
        }
      }
    });
  });

  group('AppUpdaterService HTTP integration', () {
    late HttpServer server;
    late String baseUrl;
    late Uint8List validApkBytes;
    late String validApkSha;
    late Uint8List tamperedApkBytes;
    int mirrorDownloadHits = 0;
    int officialDownloadHits = 0;
    int sumsHits = 0;

    setUp(() async {
      mirrorDownloadHits = 0;
      officialDownloadHits = 0;
      sumsHits = 0;
      validApkBytes = Uint8List.fromList(
        List<int>.generate(128 * 1024, (i) => (i * 31 + 7) & 0xff),
      );
      validApkSha = sha256.convert(validApkBytes).toString().toLowerCase();
      tamperedApkBytes = Uint8List.fromList(validApkBytes);
      tamperedApkBytes[4096] ^= 0xff;

      server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      baseUrl = 'http://127.0.0.1:${server.port}';

      server.listen((req) async {
        final path = req.uri.path;
        final page = int.tryParse(req.uri.queryParameters['page'] ?? '1') ?? 1;

        if (path == '/releases') {
          req.response.headers.contentType = ContentType.json;
          if (page == 1) {
            // 第一页塞满 50 条桌面端 v* Release，验证自动翻页找到第二页的 mobile-v*
            final desktopList = List.generate(
              50,
              (i) => {
                'tag_name': 'v1.14.${50 - i}',
                'draft': false,
                'prerelease': false,
                'html_url': '$baseUrl/desktop/$i',
                'published_at': '2026-12-01T00:00:00Z',
                'body': 'desktop',
                'assets': [],
              },
            );
            req.response.write(jsonEncode(desktopList));
          } else {
            req.response.write(jsonEncode([
              {
                'tag_name': 'mobile-v1.0.2',
                'draft': false,
                'prerelease': false,
                'html_url': '$baseUrl/releases/tag/mobile-v1.0.2',
                'published_at': '2026-12-03T10:00:00Z',
                'body': '## Mobile v1.0.2\n- Added in-app updater',
                'assets': [
                  {
                    'name': 'Mini-Term-Mobile_1.0.2_android-x86_64.apk',
                    'size': validApkBytes.length,
                    'browser_download_url':
                        '$baseUrl/official/Mini-Term-Mobile_1.0.2_android-x86_64.apk',
                    // 故意省略 digest，测试回退拉官方 SHA256SUMS.txt
                  },
                  {
                    'name': 'SHA256SUMS.txt',
                    'size': 200,
                    'browser_download_url': '$baseUrl/official/SHA256SUMS.txt',
                  },
                ],
              },
            ]));
          }
          await req.response.close();
          return;
        }

        if (path == '/official/SHA256SUMS.txt') {
          sumsHits += 1;
          req.response.write(
            '$validApkSha  Mini-Term-Mobile_1.0.2_android-x86_64.apk\n',
          );
          await req.response.close();
          return;
        }

        if (path == '/official/Mini-Term-Mobile_1.0.2_android-x86_64.apk') {
          officialDownloadHits += 1;
          req.response.contentLength = validApkBytes.length;
          req.response.add(validApkBytes);
          await req.response.close();
          return;
        }

        if (path == '/mirror/mobile-v1.0.2/Mini-Term-Mobile_1.0.2_android-x86_64.apk') {
          mirrorDownloadHits += 1;
          req.response.contentLength = validApkBytes.length;
          req.response.add(validApkBytes);
          await req.response.close();
          return;
        }

        if (path == '/tampered/Mini-Term-Mobile_1.0.2_android-x86_64.apk') {
          req.response.contentLength = tamperedApkBytes.length;
          req.response.add(tamperedApkBytes);
          await req.response.close();
          return;
        }

        if (path == '/oversized/Mini-Term-Mobile_1.0.2_android-x86_64.apk') {
          final big = Uint8List(validApkBytes.length + 1024);
          req.response.contentLength = big.length;
          req.response.add(big);
          await req.response.close();
          return;
        }

        req.response.statusCode = 404;
        await req.response.close();
      });
    });

    tearDown(() async {
      await server.close(force: true);
    });

    test('paginates past desktop v* releases, downloads via mirror while verifying official SHA256SUMS, and reuses cache', () async {
      final tmp = await Directory.systemTemp.createTemp('mt_upd_e2e_');
      addTearDown(() => tmp.delete(recursive: true));

      final service = AppUpdaterService(
        releasesApiUrl: '$baseUrl/releases',
        sha256FileOverride: (_) async => null, // 强制走纯 Dart crypto 回退校验
      );

      final check = await service.checkForUpdates(
        currentVersion: '1.0.0',
        includePrerelease: false,
        supportedAbis: const ['x86_64', 'arm64-v8a'],
        canInstallApk: true,
      );
      expect(check.error, isNull);
      expect(check.hasUpdate, isTrue);
      expect(check.latestRelease!.tag, 'mobile-v1.0.2');
      expect(
        check.matchedAsset!.name,
        'Mini-Term-Mobile_1.0.2_android-x86_64.apk',
      );

      final stages = <Type>[];
      final res = await service.downloadApk(
        release: check.latestRelease!,
        asset: check.matchedAsset!,
        updatesDirPath: tmp.path,
        downloadTemplate: '$baseUrl/mirror/{tag}/{asset}',
        onStage: (s) => stages.add(s.runtimeType),
        isCancelled: () => false,
      );

      expect(res.cancelled, isFalse);
      expect(res.error, isNull);
      expect(res.filePath, isNotNull);
      expect(await File(res.filePath!).exists(), isTrue);
      expect(sumsHits, 1, reason: 'SHA256SUMS 必须直连官方拉取');
      expect(mirrorDownloadHits, 1, reason: '安装包走镜像下载');
      expect(officialDownloadHits, 0);
      expect(stages, contains(UpdateStageFetchingChecksum));
      expect(stages, contains(UpdateStageDownloading));
      expect(stages, contains(UpdateStageVerifying));

      // 第二次调用应直接复用本地已校验缓存，不重下
      final res2 = await service.downloadApk(
        release: check.latestRelease!,
        asset: check.matchedAsset!,
        updatesDirPath: tmp.path,
        downloadTemplate: '$baseUrl/mirror/{tag}/{asset}',
        onStage: (_) {},
        isCancelled: () => false,
      );
      expect(res2.error, isNull);
      expect(res2.filePath, res.filePath);
      expect(mirrorDownloadHits, 1);
    });

    test('rejects tampered mirror APK with UpdateErrorKind.integrity and deletes temp file', () async {
      final tmp = await Directory.systemTemp.createTemp('mt_upd_tamper_');
      addTearDown(() => tmp.delete(recursive: true));

      final service = AppUpdaterService(
        sha256FileOverride: (_) async => null,
      );
      final asset = MobileReleaseAsset(
        name: 'Mini-Term-Mobile_1.0.2_android-x86_64.apk',
        size: validApkBytes.length,
        downloadUrl: '$baseUrl/official/Mini-Term-Mobile_1.0.2_android-x86_64.apk',
        sha256: validApkSha,
      );
      final release = MobileReleaseInfo(
        tag: 'mobile-v1.0.2',
        version: '1.0.2',
        htmlUrl: '$baseUrl/releases/tag/mobile-v1.0.2',
        publishedAt: '2026-12-03T10:00:00Z',
        body: '',
        prerelease: false,
        assets: [asset],
      );

      final res = await service.downloadApk(
        release: release,
        asset: asset,
        updatesDirPath: tmp.path,
        downloadTemplate: '$baseUrl/tampered/{asset}',
        onStage: (_) {},
        isCancelled: () => false,
      );

      expect(res.filePath, isNull);
      expect(res.error?.kind, UpdateErrorKind.integrity);
      final leftoverParts = tmp
          .listSync(recursive: true)
          .whereType<File>()
          .toList();
      expect(leftoverParts, isEmpty);
    });

    test('fails closed when neither API digest nor SHA256SUMS.txt is available', () async {
      final tmp = await Directory.systemTemp.createTemp('mt_upd_nochecksum_');
      addTearDown(() => tmp.delete(recursive: true));

      final service = AppUpdaterService(
        sha256FileOverride: (_) async => null,
      );
      final asset = MobileReleaseAsset(
        name: 'Mini-Term-Mobile_1.0.2_android-x86_64.apk',
        size: validApkBytes.length,
        downloadUrl: '$baseUrl/official/Mini-Term-Mobile_1.0.2_android-x86_64.apk',
      );
      final release = MobileReleaseInfo(
        tag: 'mobile-v1.0.2',
        version: '1.0.2',
        htmlUrl: '$baseUrl/releases/tag/mobile-v1.0.2',
        publishedAt: '',
        body: '',
        prerelease: false,
        assets: [asset],
      );

      final res = await service.downloadApk(
        release: release,
        asset: asset,
        updatesDirPath: tmp.path,
        onStage: (_) {},
        isCancelled: () => false,
      );

      expect(res.filePath, isNull);
      expect(res.error?.kind, UpdateErrorKind.checksumUnavailable);
      expect(officialDownloadHits, 0);
    });

    test('aborts oversized download immediately with UpdateErrorKind.tooLarge', () async {
      final tmp = await Directory.systemTemp.createTemp('mt_upd_big_');
      addTearDown(() => tmp.delete(recursive: true));

      final service = AppUpdaterService(
        sha256FileOverride: (_) async => null,
      );
      final asset = MobileReleaseAsset(
        name: 'Mini-Term-Mobile_1.0.2_android-x86_64.apk',
        size: validApkBytes.length,
        downloadUrl: '$baseUrl/official/Mini-Term-Mobile_1.0.2_android-x86_64.apk',
        sha256: validApkSha,
      );
      final release = MobileReleaseInfo(
        tag: 'mobile-v1.0.2',
        version: '1.0.2',
        htmlUrl: '',
        publishedAt: '',
        body: '',
        prerelease: false,
        assets: [asset],
      );

      final res = await service.downloadApk(
        release: release,
        asset: asset,
        updatesDirPath: tmp.path,
        downloadTemplate: '$baseUrl/oversized/{asset}',
        onStage: (_) {},
        isCancelled: () => false,
      );

      expect(res.filePath, isNull);
      expect(res.error?.kind, UpdateErrorKind.tooLarge);
    });
  });
}
