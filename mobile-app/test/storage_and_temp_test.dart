import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:mini_term_mobile/src/services/local_storage.dart';
import 'package:mini_term_mobile/src/ui/widgets/attachment_strip.dart';

import 'support/fakes.dart';

const _desktopsJson =
    '[{"key":"wss://r/ws/mobile::d1","relayWsUrl":"wss://r/ws/mobile",'
    '"relayDisplayUrl":"r","desktopId":"d1","desktopName":"Mac",'
    '"credential":"c1","updatedAtMs":5}]';

void main() {
  group('LocalStorageService.loadDesktops', () {
    test('retries transient secure-storage read failures', () async {
      final secure = MemorySecureStorage(
        data: {
          'mt.mobile.saved_desktops.v1': _desktopsJson,
          'mt.mobile.active_desktop_key.v1': 'wss://r/ws/mobile::d1',
        },
        failingReads: 2,
      );
      final storage = LocalStorageService(
        secureStorage: secure,
        secureReadRetryDelays: const [Duration.zero, Duration.zero, Duration.zero],
      );

      final loaded = await storage.loadDesktops();
      expect(loaded.desktops.single.desktopId, 'd1');
      expect(loaded.desktops.single.desktopName, 'Mac');
      expect(loaded.activeDesktopKey, 'wss://r/ws/mobile::d1');
      // 两次失败 + 一次成功（两条记录）
      expect(secure.readCalls, 4);
    });

    test('falls back to an empty list only after every retry failed', () async {
      final secure = MemorySecureStorage(
        data: {'mt.mobile.saved_desktops.v1': _desktopsJson},
        failingReads: 100,
      );
      final storage = LocalStorageService(
        secureStorage: secure,
        secureReadRetryDelays: const [Duration.zero, Duration.zero],
      );

      final loaded = await storage.loadDesktops();
      expect(loaded.desktops, isEmpty);
      expect(loaded.activeDesktopKey, isNull);
      expect(secure.readCalls, 3);
    });

    test('malformed content is not retried and keeps the old fallback', () async {
      final secure = MemorySecureStorage(
        data: {'mt.mobile.saved_desktops.v1': '{not json'},
      );
      final storage = LocalStorageService(
        secureStorage: secure,
        secureReadRetryDelays: const [Duration.zero, Duration.zero],
      );

      final loaded = await storage.loadDesktops();
      expect(loaded.desktops, isEmpty);
      expect(secure.readCalls, 2);

      secure.data['mt.mobile.saved_desktops.v1'] =
          '[{"key":"k","relayWsUrl":"wss://r/ws/mobile"}]';
      expect((await storage.loadDesktops()).desktops, isEmpty);
    });
  });

  group('adoptPickerTempFile', () {
    late Directory tempRoot;
    late Directory managed;
    late Directory outside;

    setUp(() async {
      tempRoot = await Directory.systemTemp.createTemp('mt_adopt_root_');
      managed = Directory('${tempRoot.path}${Platform.pathSeparator}mt_uploads');
      outside = await Directory.systemTemp.createTemp('mt_adopt_outside_');
    });

    tearDown(() async {
      for (final d in [tempRoot, outside]) {
        if (await d.exists()) await d.delete(recursive: true);
      }
    });

    test('moves a picker copy from the temp dir into the managed upload dir', () async {
      final sub = await Directory(
        '${tempRoot.path}${Platform.pathSeparator}picker_uuid',
      ).create();
      final copy = File('${sub.path}${Platform.pathSeparator}IMG 001.jpg');
      await copy.writeAsString('jpeg-bytes');

      final adopted = await adoptPickerTempFile(
        copy.path,
        tempRoot: tempRoot,
        managedDir: managed,
      );

      expect(adopted, isNot(copy.path));
      expect(await copy.exists(), isFalse);
      expect(await File(adopted).readAsString(), 'jpeg-bytes');
      expect(File(adopted).parent.absolute.path, managed.absolute.path);
      expect(adopted.endsWith('IMG_001.jpg'), isTrue);

      // 挪进托管目录后，现有的清理函数能管到它
      // （deleteManagedUploadTempFile 只认 systemTemp/mt_uploads，这里验证同目录口径即可）
      final again = await adoptPickerTempFile(
        adopted,
        tempRoot: tempRoot,
        managedDir: managed,
      );
      expect(again, adopted);
      expect(await File(adopted).exists(), isTrue);
    });

    test('never touches files outside the temp root', () async {
      final userFile =
          File('${outside.path}${Platform.pathSeparator}original.jpg');
      await userFile.writeAsString('user-owned');

      final result = await adoptPickerTempFile(
        userFile.path,
        tempRoot: tempRoot,
        managedDir: managed,
      );

      expect(result, userFile.path);
      expect(await userFile.readAsString(), 'user-owned');
      expect(await managed.exists(), isFalse);
    });

    test('falls back to the original path when the file is missing or the move fails', () async {
      final missing = '${tempRoot.path}${Platform.pathSeparator}gone.jpg';
      expect(
        await adoptPickerTempFile(
          missing,
          tempRoot: tempRoot,
          managedDir: managed,
        ),
        missing,
      );

      // 托管目录位置被同名文件占住，创建 / rename 失败 → 原样返回原路径，文件不受影响
      final copy = File('${tempRoot.path}${Platform.pathSeparator}shot.jpg');
      await copy.writeAsString('x');
      final blocker = File(
        '${tempRoot.path}${Platform.pathSeparator}blocked_uploads',
      );
      await blocker.writeAsString('i am a file, not a dir');
      final result = await adoptPickerTempFile(
        copy.path,
        tempRoot: tempRoot,
        managedDir: Directory(blocker.path),
      );
      expect(result, copy.path);
      expect(await copy.readAsString(), 'x');
      expect(adoptPickerTempFile('', tempRoot: tempRoot), completion(''));
    });
  });
}
