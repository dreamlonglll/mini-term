import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

import '../../rust/api/types.dart';
import '../../state/app_controller.dart';
import '../../state/pairing_confirm.dart';
import '../../theme/app_theme.dart';
import 'pairing_confirm_dialog.dart';

/// 粘贴配对链接底部抽屉：实时调用 Rust `parsePairingUrl` 校验并展示中转地址预览。
Future<void> showPastePairingLinkSheet({
  required BuildContext context,
  required AppController controller,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    builder: (ctx) => _PastePairingLinkSheet(controller: controller),
  );
}

class _PastePairingLinkSheet extends StatefulWidget {
  const _PastePairingLinkSheet({required this.controller});

  final AppController controller;

  @override
  State<_PastePairingLinkSheet> createState() => _PastePairingLinkSheetState();
}

class _PastePairingLinkSheetState extends State<_PastePairingLinkSheet> {
  final _inputController = TextEditingController();
  UiParsedLink? _parsed;
  String? _error;
  bool _submitting = false;

  @override
  void dispose() {
    _inputController.dispose();
    super.dispose();
  }

  void _onChanged(String raw) {
    final trimmed = raw.trim();
    if (trimmed.isEmpty) {
      setState(() {
        _parsed = null;
        _error = null;
      });
      return;
    }
    try {
      final parsed = widget.controller.parsePairingLink(trimmed);
      setState(() {
        _parsed = parsed;
        _error = null;
      });
    } catch (e) {
      setState(() {
        _parsed = null;
        _error = widget.controller.strings.localizeCoreError(e.toString());
      });
    }
  }

  Future<void> _pasteClipboard() async {
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text?.trim();
    if (text == null || text.isEmpty) return;
    _inputController.text = text;
    _inputController.selection = TextSelection.collapsed(offset: text.length);
    _onChanged(text);
  }

  Future<void> _submit() async {
    final text = _inputController.text.trim();
    if (text.isEmpty || _submitting) return;
    setState(() {
      _submitting = true;
      _error = null;
    });
    try {
      await widget.controller.pairWithLink(text);
      HapticFeedback.mediumImpact();
      if (mounted) Navigator.of(context).pop();
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _submitting = false;
        _error = widget.controller.strings.localizeCoreError(e.toString());
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final s = widget.controller.strings;
    final c = context.appColors;
    final viewInsets = MediaQuery.viewInsetsOf(context);

    return SafeArea(
      top: false,
      child: Padding(
        padding: EdgeInsets.fromLTRB(20, 4, 20, 20 + viewInsets.bottom),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                Text(
                  s.pasteLinkTitle,
                  style: TextStyle(
                    fontSize: 18,
                    fontWeight: FontWeight.w600,
                    color: c.textPrimary,
                  ),
                ),
                const Spacer(),
                TextButton.icon(
                  onPressed: _pasteClipboard,
                  icon: const Icon(Icons.content_paste_rounded, size: 17),
                  label: Text(s.pasteFromClipboard),
                ),
              ],
            ),
            const SizedBox(height: 10),
            TextField(
              controller: _inputController,
              autofocus: true,
              minLines: 2,
              maxLines: 4,
              keyboardType: TextInputType.url,
              textInputAction: TextInputAction.done,
              onChanged: _onChanged,
              onSubmitted: (_) => _submit(),
              decoration: InputDecoration(
                hintText: s.pasteLinkPlaceholder,
              ),
              style: const TextStyle(fontSize: 14, fontFamily: 'monospace'),
            ),
            if (_parsed != null) ...[
              const SizedBox(height: 10),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
                decoration: BoxDecoration(
                  color: c.bgBase,
                  borderRadius: BorderRadius.circular(12),
                  border: Border.all(color: c.borderSubtle),
                ),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        Icon(Icons.dns_rounded, size: 15, color: c.accent),
                        const SizedBox(width: 6),
                        Expanded(
                          child: Text(
                            _parsed!.relayDisplayUrl,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              fontSize: 13,
                              fontWeight: FontWeight.w600,
                              color: c.textPrimary,
                            ),
                          ),
                        ),
                        const SizedBox(width: 6),
                        RelaySecurityBadge(
                          plaintext: isPlaintextRelayUrl(_parsed!.relayWsUrl),
                          strings: s,
                        ),
                      ],
                    ),
                    if (_parsed!.desktopId != null || _parsed!.pairingCode != null) ...[
                      const SizedBox(height: 4),
                      Text(
                        [
                          if (_parsed!.desktopId != null)
                            'desktop: ${_parsed!.desktopId}',
                          if (_parsed!.pairingCode != null)
                            'pair: ${_parsed!.pairingCode}',
                        ].join('  ·  '),
                        style: TextStyle(
                          fontSize: 12,
                          fontFamily: 'monospace',
                          color: c.textMuted,
                        ),
                      ),
                    ],
                  ],
                ),
              ),
              if (isPlaintextRelayUrl(_parsed!.relayWsUrl)) ...[
                const SizedBox(height: 8),
                PlaintextRelayWarning(strings: s),
              ],
            ],
            if (_error != null) ...[
              const SizedBox(height: 8),
              Text(
                _error!,
                style: TextStyle(fontSize: 12.5, color: c.error),
              ),
            ],
            const SizedBox(height: 14),
            FilledButton(
              onPressed: _submitting || _inputController.text.trim().isEmpty
                  ? null
                  : _submit,
              style: FilledButton.styleFrom(
                minimumSize: const Size.fromHeight(48),
                shape: RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(14),
                ),
              ),
              child: _submitting
                  ? const SizedBox(
                      width: 20,
                      height: 20,
                      child: CircularProgressIndicator(strokeWidth: 2.2),
                    )
                  : Text(
                      s.connectAction,
                      style: const TextStyle(
                        fontSize: 15,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
            ),
          ],
        ),
      ),
    );
  }
}

/// 原生全屏扫码页（支持手电筒与一键降级到粘贴配对链接）。
class QrScannerScreen extends StatefulWidget {
  const QrScannerScreen({
    super.key,
    required this.controller,
  });

  final AppController controller;

  @override
  State<QrScannerScreen> createState() => _QrScannerScreenState();
}

class _QrScannerScreenState extends State<QrScannerScreen> {
  final MobileScannerController _scanner = MobileScannerController(
    detectionSpeed: DetectionSpeed.normal,
    formats: const [BarcodeFormat.qrCode],
  );
  bool _handled = false;
  bool _torchOn = false;
  String? _scanFeedback;

  /// 用户在确认框里拒绝过的链接：相机重启后不再对着同一张码反复弹框。
  String? _declinedRaw;

  @override
  void dispose() {
    _scanner.dispose();
    super.dispose();
  }

  Future<void> _onDetect(BarcodeCapture capture) async {
    if (_handled) return;
    for (final barcode in capture.barcodes) {
      final raw = barcode.rawValue?.trim();
      if (raw == null || raw.isEmpty) continue;
      if (raw == _declinedRaw) continue;
      final UiParsedLink parsed;
      try {
        parsed = widget.controller.parsePairingLink(raw);
      } catch (_) {
        if (mounted && _scanFeedback == null) {
          setState(() => _scanFeedback = raw);
        }
        continue;
      }

      _handled = true;
      HapticFeedback.mediumImpact();
      await _scanner.stop();

      // 明文（非 wss://）链接先走与深链同一个确认框；加密链接维持直接配对
      if (pairingLinkNeedsConfirmation(parsed, PairingLinkOrigin.qrScan)) {
        if (!mounted) return;
        final confirmed = await showPairingConfirmDialog(
          context: context,
          strings: widget.controller.strings,
          request: widget.controller.describePairingLink(raw, parsed),
        );
        if (!mounted) return;
        if (!confirmed) {
          _declinedRaw = raw;
          _handled = false;
          setState(() => _scanFeedback = widget.controller.strings.scanDeclinedHint);
          await _scanner.start();
          return;
        }
      }

      try {
        await widget.controller.pairWithLink(raw);
        if (mounted) Navigator.of(context).pop();
      } catch (e) {
        _handled = false;
        await _scanner.start();
        if (mounted) {
          setState(
            () => _scanFeedback =
                widget.controller.strings.localizeCoreError(e.toString()),
          );
        }
      }
      return;
    }
  }

  @override
  Widget build(BuildContext context) {
    final s = widget.controller.strings;
    final c = context.appColors;

    return Scaffold(
      backgroundColor: Colors.black,
      appBar: AppBar(
        backgroundColor: Colors.black.withValues(alpha: 0.72),
        foregroundColor: Colors.white,
        title: Text(
          s.scanTitle,
          style: const TextStyle(fontSize: 17, fontWeight: FontWeight.w600),
        ),
        actions: [
          IconButton(
            onPressed: () async {
              await _scanner.toggleTorch();
              if (mounted) setState(() => _torchOn = !_torchOn);
            },
            icon: Icon(
              _torchOn ? Icons.flash_on_rounded : Icons.flash_off_rounded,
            ),
          ),
        ],
      ),
      body: Stack(
        fit: StackFit.expand,
        children: [
          MobileScanner(
            controller: _scanner,
            onDetect: _onDetect,
            errorBuilder: (context, error) {
              return Center(
                child: Padding(
                  padding: const EdgeInsets.all(28),
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Icon(
                        Icons.videocam_off_rounded,
                        size: 48,
                        color: c.textMuted,
                      ),
                      const SizedBox(height: 16),
                      Text(
                        s.cameraPermissionDenied,
                        textAlign: TextAlign.center,
                        style: const TextStyle(
                          color: Colors.white,
                          fontSize: 15,
                          height: 1.5,
                        ),
                      ),
                      const SizedBox(height: 20),
                      FilledButton.icon(
                        onPressed: () {
                          Navigator.of(context).pop(true);
                        },
                        icon: const Icon(Icons.link_rounded),
                        label: Text(s.pasteLinkAction),
                      ),
                    ],
                  ),
                ),
              );
            },
          ),
          // 居中取景框指示
          IgnorePointer(
            child: Center(
              child: Container(
                width: 248,
                height: 248,
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(24),
                  border: Border.all(
                    color: c.accent.withValues(alpha: 0.92),
                    width: 2.5,
                  ),
                ),
              ),
            ),
          ),
          Positioned(
            left: 24,
            right: 24,
            bottom: 36,
            child: SafeArea(
              top: false,
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 14,
                      vertical: 10,
                    ),
                    decoration: BoxDecoration(
                      color: Colors.black.withValues(alpha: 0.65),
                      borderRadius: BorderRadius.circular(12),
                    ),
                    child: Text(
                      _scanFeedback == null
                          ? s.scanOverlayHint
                          : _scanFeedback!,
                      textAlign: TextAlign.center,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: _scanFeedback == null
                            ? Colors.white
                            : c.attention,
                        fontSize: 13.5,
                      ),
                    ),
                  ),
                  const SizedBox(height: 14),
                  OutlinedButton.icon(
                    style: OutlinedButton.styleFrom(
                      foregroundColor: Colors.white,
                      side: const BorderSide(color: Colors.white38),
                      backgroundColor: Colors.black.withValues(alpha: 0.45),
                    ),
                    onPressed: () {
                      Navigator.of(context).pop(true);
                    },
                    icon: const Icon(Icons.link_rounded, size: 18),
                    label: Text(s.pasteLinkAction),
                  ),
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}
