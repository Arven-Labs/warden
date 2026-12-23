import 'package:flutter/material.dart';

import '../l10n/generated/app_localizations.dart';

enum PairingHostStatus { idle, hosting, completed, failed }

/// Showing a pairing code to another device. The Sync screen owns it, so what it shows lasts as long as the screen does.
class PairingHostController extends ChangeNotifier {
  PairingHostController({required this.begin, required this.wait, required this.onError, required this.onPaired});

  /// Starts listening and returns the code to show.
  final Future<String> Function() begin;

  /// Returns when the other device has the key; throws when the pairing ends without that.
  final Future<void> Function() wait;

  final void Function(String? message) onError;
  final Future<void> Function() onPaired;

  PairingHostStatus _status = PairingHostStatus.idle;
  String? _code;
  bool _disposed = false;

  PairingHostStatus get status => _status;
  String? get code => _code;

  void _set(PairingHostStatus status) {
    _status = status;
    notifyListeners();
  }

  Future<void> start() async {
    onError(null);
    _code = null;
    _set(PairingHostStatus.hosting);
    try {
      final code = await begin();
      if (_disposed) return;
      _code = code;
      notifyListeners();
      await wait();
      if (_disposed) return;
      _set(PairingHostStatus.completed);
      await onPaired();
    } catch (e) {
      if (_disposed) return;
      _code = null; // whoever heard the failed exchange may know it
      _set(PairingHostStatus.failed);
      onError(e.toString());
    }
  }

  @override
  void dispose() {
    _disposed = true;
    super.dispose();
  }
}

class PairingHostView extends StatelessWidget {
  const PairingHostView({super.key, required this.controller, required this.completed});

  final PairingHostController controller;

  /// What the screen shows once the other device has the key.
  final Widget completed;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(listenable: controller, builder: (context, _) => _content(context));
  }

  Widget _content(BuildContext context) {
    final l10n = AppLocalizations.of(context);
    final code = controller.code;
    switch (controller.status) {
      case PairingHostStatus.idle:
        return OutlinedButton(onPressed: controller.start, child: Text(l10n.syncShowCode));
      case PairingHostStatus.failed:
        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (code != null) _PairingCodeText(code: code),
            OutlinedButton(onPressed: controller.start, child: Text(l10n.syncShowCode)),
          ],
        );
      case PairingHostStatus.hosting:
        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (code != null) _PairingCodeText(code: code),
            const SizedBox(height: 4),
            Text(l10n.syncWaitingDevice),
          ],
        );
      case PairingHostStatus.completed:
        return completed;
    }
  }
}

class _PairingCodeText extends StatelessWidget {
  const _PairingCodeText({required this.code});

  final String code;

  @override
  Widget build(BuildContext context) {
    return SelectableText(code, style: Theme.of(context).textTheme.headlineSmall?.copyWith(letterSpacing: 4));
  }
}
