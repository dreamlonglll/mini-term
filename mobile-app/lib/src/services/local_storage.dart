import 'dart:convert';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../i18n/app_strings.dart';
import '../rust/api/types.dart';

class StoredDesktopData {
  const StoredDesktopData({
    required this.desktops,
    required this.activeDesktopKey,
  });

  final List<UiSavedDesktop> desktops;
  final String? activeDesktopKey;
}

enum TermRenderMode { reflow, grid }

class StoredPreferences {
  const StoredPreferences({
    required this.lang,
    required this.themeMode,
    required this.termRenderMode,
    required this.termFontSize,
    required this.includePrerelease,
    required this.ignoredUpdateVersion,
    required this.updateDownloadMirror,
  });

  final AppLang lang;
  final ThemeMode themeMode;
  final TermRenderMode termRenderMode;
  final int termFontSize;
  final bool includePrerelease;
  final String? ignoredUpdateVersion;
  final String? updateDownloadMirror;
}

/// 本机安全存储（Android Keystore / iOS Keychain 保存配对凭证）与 UI 偏好持久化。
class LocalStorageService {
  LocalStorageService({
    FlutterSecureStorage? secureStorage,
  }) : _secure = secureStorage ??
            const FlutterSecureStorage(
              iOptions: IOSOptions(
                accessibility: KeychainAccessibility.first_unlock_this_device,
              ),
            );

  static const _desktopsKey = 'mt.mobile.saved_desktops.v1';
  static const _activeDesktopKey = 'mt.mobile.active_desktop_key.v1';
  static const _langKey = 'mt.mobile.lang';
  static const _themeKey = 'mt.mobile.theme';
  static const _termModeKey = 'mt.mobile.term_mode';
  static const _termFontSizeKey = 'mt.mobile.term_font_size';
  static const _updatePrereleaseKey = 'mt.mobile.update_prerelease';
  static const _ignoredUpdateVersionKey = 'mt.mobile.ignored_update_version';
  static const _updateDownloadMirrorKey = 'mt.mobile.update_download_mirror';

  static const int minTermFontSize = 10;
  static const int maxTermFontSize = 18;
  static const int defaultTermFontSize = 12;

  final FlutterSecureStorage _secure;

  Future<StoredDesktopData> loadDesktops() async {
    try {
      final raw = await _secure.read(key: _desktopsKey);
      final active = await _secure.read(key: _activeDesktopKey);
      if (raw == null || raw.isEmpty) {
        return const StoredDesktopData(desktops: [], activeDesktopKey: null);
      }
      final decoded = jsonDecode(raw);
      if (decoded is! List) {
        return const StoredDesktopData(desktops: [], activeDesktopKey: null);
      }
      final desktops = <UiSavedDesktop>[];
      for (final item in decoded) {
        if (item is! Map) continue;
        final key = item['key'];
        final relayWsUrl = item['relayWsUrl'];
        final relayDisplayUrl = item['relayDisplayUrl'];
        final desktopId = item['desktopId'];
        final credential = item['credential'];
        final updatedAtMs = item['updatedAtMs'];
        final desktopName = item['desktopName'];
        if (key is! String ||
            relayWsUrl is! String ||
            relayDisplayUrl is! String ||
            desktopId is! String ||
            credential is! String ||
            credential.isEmpty) {
          continue;
        }
        desktops.add(
          UiSavedDesktop(
            key: key,
            relayWsUrl: relayWsUrl,
            relayDisplayUrl: relayDisplayUrl,
            desktopId: desktopId,
            desktopName: desktopName is String && desktopName.trim().isNotEmpty
                ? desktopName.trim()
                : null,
            credential: credential,
            updatedAtMs: updatedAtMs is int ? updatedAtMs : 0,
          ),
        );
      }
      return StoredDesktopData(
        desktops: desktops,
        activeDesktopKey: active?.isNotEmpty == true ? active : null,
      );
    } catch (_) {
      return const StoredDesktopData(desktops: [], activeDesktopKey: null);
    }
  }

  Future<void> saveDesktops(
    List<UiSavedDesktop> desktops,
    String? activeDesktopKey,
  ) async {
    try {
      final encoded = jsonEncode(
        desktops
            .map(
              (d) => {
                'key': d.key,
                'relayWsUrl': d.relayWsUrl,
                'relayDisplayUrl': d.relayDisplayUrl,
                'desktopId': d.desktopId,
                'desktopName': d.desktopName,
                'credential': d.credential,
                'updatedAtMs': d.updatedAtMs,
              },
            )
            .toList(growable: false),
      );
      await _secure.write(key: _desktopsKey, value: encoded);
      if (activeDesktopKey != null && activeDesktopKey.isNotEmpty) {
        await _secure.write(key: _activeDesktopKey, value: activeDesktopKey);
      } else {
        await _secure.delete(key: _activeDesktopKey);
      }
    } catch (_) {
      // 安全存储异常时不阻塞内存态继续工作。
    }
  }

  Future<StoredPreferences> loadPreferences(Locale systemLocale) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      final savedLang = prefs.getString(_langKey);
      final lang = switch (savedLang) {
        'zh' => AppLang.zh,
        'en' => AppLang.en,
        _ => systemLocale.languageCode.toLowerCase().startsWith('zh')
            ? AppLang.zh
            : AppLang.en,
      };
      final savedTheme = prefs.getString(_themeKey);
      final themeMode = switch (savedTheme) {
        'dark' => ThemeMode.dark,
        'light' => ThemeMode.light,
        'system' => ThemeMode.system,
        _ => ThemeMode.dark,
      };
      final savedTermMode = prefs.getString(_termModeKey);
      final termRenderMode = savedTermMode == 'grid'
          ? TermRenderMode.grid
          : TermRenderMode.reflow;
      final savedFontSize = prefs.getInt(_termFontSizeKey);
      final termFontSize = (savedFontSize != null &&
              savedFontSize >= minTermFontSize &&
              savedFontSize <= maxTermFontSize)
          ? savedFontSize
          : defaultTermFontSize;
      final includePrerelease = prefs.getBool(_updatePrereleaseKey) ?? false;
      final rawIgnored = prefs.getString(_ignoredUpdateVersionKey)?.trim();
      final ignoredUpdateVersion =
          (rawIgnored != null && rawIgnored.isNotEmpty) ? rawIgnored : null;
      final rawMirror = prefs.getString(_updateDownloadMirrorKey)?.trim();
      final updateDownloadMirror =
          (rawMirror != null && rawMirror.isNotEmpty) ? rawMirror : null;
      return StoredPreferences(
        lang: lang,
        themeMode: themeMode,
        termRenderMode: termRenderMode,
        termFontSize: termFontSize,
        includePrerelease: includePrerelease,
        ignoredUpdateVersion: ignoredUpdateVersion,
        updateDownloadMirror: updateDownloadMirror,
      );
    } catch (_) {
      return const StoredPreferences(
        lang: AppLang.zh,
        themeMode: ThemeMode.dark,
        termRenderMode: TermRenderMode.reflow,
        termFontSize: defaultTermFontSize,
        includePrerelease: false,
        ignoredUpdateVersion: null,
        updateDownloadMirror: null,
      );
    }
  }

  Future<void> saveLang(AppLang lang) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setString(_langKey, lang == AppLang.zh ? 'zh' : 'en');
    } catch (_) {}
  }

  Future<void> saveThemeMode(ThemeMode mode) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      final value = switch (mode) {
        ThemeMode.dark => 'dark',
        ThemeMode.light => 'light',
        ThemeMode.system => 'system',
      };
      await prefs.setString(_themeKey, value);
    } catch (_) {}
  }

  Future<void> saveTermRenderMode(TermRenderMode mode) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setString(
        _termModeKey,
        mode == TermRenderMode.grid ? 'grid' : 'reflow',
      );
    } catch (_) {}
  }

  Future<void> saveTermFontSize(int size) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setInt(
        _termFontSizeKey,
        size.clamp(minTermFontSize, maxTermFontSize),
      );
    } catch (_) {}
  }

  Future<void> saveIncludePrerelease(bool value) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setBool(_updatePrereleaseKey, value);
    } catch (_) {}
  }

  Future<void> saveIgnoredUpdateVersion(String? version) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      final trimmed = version?.trim() ?? '';
      if (trimmed.isEmpty) {
        await prefs.remove(_ignoredUpdateVersionKey);
      } else {
        await prefs.setString(_ignoredUpdateVersionKey, trimmed);
      }
    } catch (_) {}
  }

  Future<void> saveUpdateDownloadMirror(String? template) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      final trimmed = template?.trim() ?? '';
      if (trimmed.isEmpty) {
        await prefs.remove(_updateDownloadMirrorKey);
      } else {
        await prefs.setString(_updateDownloadMirrorKey, trimmed);
      }
    } catch (_) {}
  }
}
