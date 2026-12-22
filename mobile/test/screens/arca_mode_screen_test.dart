import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mobile/l10n/generated/app_localizations.dart';
import 'package:mobile/l10n/generated/app_localizations_en.dart';
import 'package:mobile/l10n/generated/app_localizations_pt.dart';
import 'package:mobile/screens/arca_mode_screen.dart';
import 'package:mobile/services/arca_mode_flow.dart';
import 'package:mobile/services/arca_pair_flow.dart';
import 'package:mobile/services/connection_settings.dart';
import 'package:mobile/services/secure_window.dart';
import 'package:mobile/src/rust/api/arca_mode.dart' as bridge;
import 'package:mobile/src/rust/api/arca_pair.dart' as bridge_pair;
import 'package:mobile/src/rust/api/arca_rotation.dart' as bridge_rot;
import 'package:shared_preferences/shared_preferences.dart';

import '../helpers/test_app.dart';

/// A stand-in for the Rust bridge: records what the screen asks and answers from what the test set up.
class FakeBackend implements ArcaModeBackend {
  FakeBackend({this.on = false, this.sendPending = false});

  bool on;
  bool sendPending;

  /// Thrown by `enable` when set; `enableLeavesItOn` says whether the mode ended up on anyway (the process died after saving it).
  bridge.ArcaModeFailure? enableFailure;
  bool enableLeavesItOn = false;
  bridge.ArcaModeFailure? syncFailure;
  bridge.ArcaSyncDto syncResult = const bridge.ArcaSyncDto(snapshotCreated: false, pulled: 2, merges: 0, conflicts: 0, filesChanged: 2, pushed: 0, vaultEmptied: false);
  List<bridge.PendingEpochDto> epochs = [];
  int acknowledgeReturns = 1;

  /// When set, reading the mode (or the newer key epochs) fails, as a hub or a disk that does not answer would make it.
  bool statusFails = false;
  bool epochsFail = false;

  int statusCalls = 0;
  int enableCalls = 0;
  int pendingCalls = 0;
  final syncCalls = <Map<String, Object>>[];
  final acknowledged = <List<bridge.PendingEpochDto>>[];

  @override
  Future<bridge.ArcaModeStatusDto> status() async {
    statusCalls++;
    if (statusFails) throw _failure(bridge.ArcaModeErrorKind.other);
    return bridge.ArcaModeStatusDto(on_: on, sendPending: sendPending);
  }

  @override
  Future<void> enable() async {
    enableCalls++;
    final failure = enableFailure;
    if (failure != null) {
      if (enableLeavesItOn) on = true;
      throw failure;
    }
    on = true;
  }

  @override
  Future<bridge.ArcaSyncDto> syncRun({required String hubUrl, required String deviceToken, required bool allowInsecureHttp}) async {
    syncCalls.add({'hubUrl': hubUrl, 'deviceToken': deviceToken, 'allowInsecureHttp': allowInsecureHttp});
    final failure = syncFailure;
    if (failure != null) throw failure;
    return syncResult;
  }

  @override
  Future<List<bridge.PendingEpochDto>> epochsPending() async {
    pendingCalls++;
    if (epochsFail) throw _failure(bridge.ArcaModeErrorKind.other);
    return List.of(epochs);
  }

  @override
  Future<int> epochsAcknowledge(List<bridge.PendingEpochDto> seen) async {
    acknowledged.add(List.of(seen));
    return acknowledgeReturns;
  }

  /// The phrase the bridge "shows": `word01` .. `word24`, and the positions (counting from 1) the person is asked to type back.
  bridge_rot.RotationStartDto rotationStart = bridge_rot.RotationStartDto(phrase: [for (var i = 1; i <= 24; i++) 'word${i.toString().padLeft(2, '0')}'], positions: Uint32List.fromList([3, 11, 20]));
  bridge_rot.ArcaRotationFailure? beginFailure;
  bridge_rot.ArcaRotationFailure? resumeFailure;
  bridge_rot.ArcaRotationFailure? confirmFailure;

  /// An error that is not the bridge's own (a panic, a broken channel): the screen cannot know whether anything was written.
  Object? confirmCrash;

  /// Holds the confirm until the test lets it go, to look at the screen while it is in flight.
  Completer<void>? confirmGate;
  int beginCalls = 0;
  int cancelCalls = 0;
  final resumed = <String>[];
  final confirmed = <({List<String> typedWords, bool revokedOnHub})>[];

  @override
  Future<bridge_rot.RotationStartDto> rotationBegin() async {
    beginCalls++;
    final failure = beginFailure;
    if (failure != null) throw failure;
    return rotationStart;
  }

  @override
  Future<void> rotationResume(String phrase) async {
    resumed.add(phrase);
    final failure = resumeFailure;
    if (failure != null) throw failure;
  }

  @override
  Future<void> rotationConfirm({required List<String> typedWords, required bool revokedOnHub}) async {
    confirmed.add((typedWords: List.of(typedWords), revokedOnHub: revokedOnHub));
    final gate = confirmGate;
    if (gate != null) await gate.future;
    final crash = confirmCrash;
    if (crash != null) throw crash;
    final failure = confirmFailure;
    if (failure != null) throw failure;
  }

  @override
  Future<void> rotationCancel() async {
    cancelCalls++;
  }
}

bridge_rot.ArcaRotationFailure _rotationFailure(bridge_rot.ArcaRotationErrorKind kind) => bridge_rot.ArcaRotationFailure(kind: kind, detail: 'english detail SECRET');

bridge.ArcaModeFailure _failure(bridge.ArcaModeErrorKind kind) => bridge.ArcaModeFailure(kind: kind, detail: 'english detail SECRET');

bridge.PendingEpochDto _epoch(int number, String hex) => bridge.PendingEpochDto(epoch: number, id: 'manifest/$hex');

const _hex1 = 'abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789';
const _hex2 = '00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff';

void _savedHub({bool tls = true, String host = 'hub.local'}) => SharedPreferences.setMockInitialValues({
      'connection.host': host,
      'connection.port': 7420,
      'connection.authKey': 'key',
      'connection.useTls': tls,
      'connection.deviceId': 'phone-1234',
      'connection.deviceToken.$host:7420': 'tok',
    });

Future<void> _show(WidgetTester tester, FakeBackend backend, {Locale locale = const Locale('en')}) async {
  await tester.pumpWidget(testApp(home: ArcaModeScreen(backend: backend), locale: locale));
  await _settle(tester);
}

// Not `pumpAndSettle`: a spinner never settles.
Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 5; i++) {
    await tester.pump(const Duration(milliseconds: 50));
  }
}

Future<void> _tap(WidgetTester tester, String key) async {
  await tester.tap(find.byKey(Key(key)));
  await _settle(tester);
}

/// Leaves the open dialog the way the Android back button does: no answer at all (`null`), neither "yes" nor "no".
Future<void> _back(WidgetTester tester) async {
  await tester.state<NavigatorState>(find.byType(Navigator).first).maybePop();
  await _settle(tester);
}

void main() {
  final en = AppLocalizationsEn();
  final pt = AppLocalizationsPt();

  group('arcaModeErrorText', () {
    test('has a sentence for every kind, in both languages, and it is translated', () {
      for (final kind in bridge.ArcaModeErrorKind.values) {
        expect(arcaModeErrorText(en, kind), isNotEmpty, reason: 'en $kind');
        expect(arcaModeErrorText(pt, kind), isNotEmpty, reason: 'pt $kind');
        expect(arcaModeErrorText(pt, kind), isNot(arcaModeErrorText(en, kind)), reason: '$kind is translated');
      }
    });

    test('tells the kinds apart, so the person is not told the wrong thing', () {
      final texts = bridge.ArcaModeErrorKind.values.map((k) => arcaModeErrorText(en, k)).toSet();
      expect(texts.length, bridge.ArcaModeErrorKind.values.length);
    });
  });

  group('epochShortId', () {
    test('keeps the first 12 hex digits after the kind', () {
      expect(epochShortId('manifest/$_hex1'), 'abcdef012345');
      expect(epochShortId('abcdef0123456789'), 'abcdef012345', reason: 'without a kind it is the same text');
      expect(epochShortId('manifest/ab'), 'ab');
    });
  });

  group('ArcaModeScreen', () {
    testWidgets('with no saved connection it says to connect first and offers no way to sync', (tester) async {
      SharedPreferences.setMockInitialValues({});
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      expect(find.text(en.arcaModeNoHub), findsOneWidget);
      expect(find.byKey(const Key('arca-mode-sync')), findsNothing);
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('with the mode off it offers to turn it on and hides the sync', (tester) async {
      _savedHub();
      await _show(tester, FakeBackend());

      expect(find.text(en.arcaModeStatusOff), findsOneWidget);
      expect(find.byKey(const Key('arca-mode-enable')), findsOneWidget);
      expect(find.byKey(const Key('arca-mode-sync')), findsNothing);
    });

    testWidgets('turning it on asks first, says what it costs, and does nothing if the person says not now', (tester) async {
      _savedHub();
      final backend = FakeBackend();
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-enable');
      expect(find.text(en.arcaModeEnableWarning), findsOneWidget);
      expect(backend.enableCalls, 0, reason: 'nothing happens before the answer');

      await _tap(tester, 'arca-mode-enable-no');
      expect(backend.enableCalls, 0);
      expect(find.text(en.arcaModeStatusOff), findsOneWidget);
    });

    testWidgets('after the yes it turns the mode on and shows the sync', (tester) async {
      _savedHub();
      final backend = FakeBackend();
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-enable');
      await _tap(tester, 'arca-mode-enable-yes');

      expect(backend.enableCalls, 1);
      expect(find.text(en.arcaModeStatusOn), findsOneWidget);
      expect(find.byKey(const Key('arca-mode-sync')), findsOneWidget);
    });

    testWidgets('a Send waiting for the phone is told in words and the mode stays off', (tester) async {
      _savedHub();
      final backend = FakeBackend(sendPending: true)..enableFailure = _failure(bridge.ArcaModeErrorKind.sendPending);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-enable');
      await _tap(tester, 'arca-mode-enable-yes');

      expect(find.text(en.arcaModeErrSendPending), findsOneWidget);
      expect(find.textContaining('english detail'), findsNothing);
      expect(find.byKey(const Key('arca-mode-sync')), findsNothing);
    });

    testWidgets('"already on" is not a failure: the screen just shows the mode on', (tester) async {
      _savedHub();
      final backend = FakeBackend()
        ..enableFailure = _failure(bridge.ArcaModeErrorKind.alreadyOn)
        ..enableLeavesItOn = true;
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-enable');
      await _tap(tester, 'arca-mode-enable-yes');

      expect(find.text(en.arcaModeStatusOn), findsOneWidget);
      expect(find.text(en.arcaModeErrAlreadyOn), findsNothing);
    });

    testWidgets('after any error on turning it on, the status is read again (the process may have saved the mode before it failed)', (tester) async {
      _savedHub();
      final backend = FakeBackend()
        ..enableFailure = _failure(bridge.ArcaModeErrorKind.other)
        ..enableLeavesItOn = true;
      await _show(tester, backend);
      final before = backend.statusCalls;

      await _tap(tester, 'arca-mode-enable');
      await _tap(tester, 'arca-mode-enable-yes');

      expect(backend.statusCalls, greaterThan(before));
      expect(find.text(en.arcaModeStatusOn), findsOneWidget);
    });

    testWidgets('with a TLS hub, sync uses https and the saved token, and never the insecure permission', (tester) async {
      _savedHub();
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-sync');

      expect(backend.syncCalls, [
        {'hubUrl': 'https://hub.local:7420', 'deviceToken': 'tok', 'allowInsecureHttp': false},
      ]);
      expect(find.text(en.arcaModeInsecureTitle), findsNothing);
      expect(find.text(en.arcaModeSynced(2)), findsOneWidget);
    });

    testWidgets('with a plain-http hub it warns first, with the address, and does not call the hub yet', (tester) async {
      _savedHub(tls: false);
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-sync');

      expect(find.text(en.arcaModeInsecureTitle), findsOneWidget);
      expect(find.text(en.arcaModeInsecureWarning('http://hub.local:7420')), findsOneWidget);
      expect(backend.syncCalls, isEmpty, reason: 'the token does not leave before the person agrees');
    });

    testWidgets('refusing the warning does not call the hub', (tester) async {
      _savedHub(tls: false);
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-sync');
      await _tap(tester, 'arca-mode-insecure-no');

      expect(backend.syncCalls, isEmpty);
      expect(find.text(en.arcaModeInsecureTitle), findsNothing);
    });

    testWidgets('after the person agrees, the cycle runs over http with the permission, and the next one in this screen does not ask again', (tester) async {
      _savedHub(tls: false);
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-sync');
      await _tap(tester, 'arca-mode-insecure-yes');
      expect(backend.syncCalls, [
        {'hubUrl': 'http://hub.local:7420', 'deviceToken': 'tok', 'allowInsecureHttp': true},
      ]);

      await _tap(tester, 'arca-mode-sync');
      expect(find.text(en.arcaModeInsecureTitle), findsNothing, reason: 'same address, same screen');
      expect(backend.syncCalls.length, 2);
      expect(backend.syncCalls.last['allowInsecureHttp'], true);
    });

    testWidgets('a hub out on the internet over plain http gets the same warning, and the token only goes after the yes', (tester) async {
      // Any network is allowed (the person's decision), so the warning is the only thing between the token and the wire.
      _savedHub(tls: false, host: 'hub.example.com');
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-sync');
      expect(find.text(en.arcaModeInsecureWarning('http://hub.example.com:7420')), findsOneWidget);
      expect(backend.syncCalls, isEmpty);

      await _tap(tester, 'arca-mode-insecure-yes');
      expect(backend.syncCalls, [
        {'hubUrl': 'http://hub.example.com:7420', 'deviceToken': 'tok', 'allowInsecureHttp': true},
      ]);
    });

    testWidgets('an IPv6 hub is written with brackets, in the warning and in the call', (tester) async {
      _savedHub(tls: false, host: '2001:db8::1');
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-sync');
      expect(find.text(en.arcaModeInsecureWarning('http://[2001:db8::1]:7420')), findsOneWidget);
      await _tap(tester, 'arca-mode-insecure-yes');

      expect(backend.syncCalls.single['hubUrl'], 'http://[2001:db8::1]:7420');
    });

    testWidgets('the agreement is not kept: opening the screen again asks again', (tester) async {
      _savedHub(tls: false);
      final backend = FakeBackend(on: true);
      await _show(tester, backend);
      await _tap(tester, 'arca-mode-sync');
      await _tap(tester, 'arca-mode-insecure-yes');

      // A new screen, as when the person leaves and comes back.
      await tester.pumpWidget(const SizedBox.shrink());
      await _show(tester, backend);
      await _tap(tester, 'arca-mode-sync');

      expect(find.text(en.arcaModeInsecureTitle), findsOneWidget);
      expect(backend.syncCalls.length, 1, reason: 'the second cycle waits for the new agreement');
    });

    testWidgets('a hub that does not know the device is told in the app\'s language, not in the hub\'s English', (tester) async {
      _savedHub();
      final backend = FakeBackend(on: true)..syncFailure = _failure(bridge.ArcaModeErrorKind.unauthorized);
      await _show(tester, backend, locale: const Locale('pt'));

      await _tap(tester, 'arca-mode-sync');

      expect(find.text(pt.arcaModeErrUnauthorized), findsOneWidget);
      expect(find.textContaining('english detail'), findsNothing);
      expect(find.textContaining('SECRET'), findsNothing);
    });

    testWidgets('a vault that was left out of the cycle because it is empty is told, not reported as synced', (tester) async {
      _savedHub();
      final backend = FakeBackend(on: true)
        ..syncResult = const bridge.ArcaSyncDto(snapshotCreated: false, pulled: 0, merges: 0, conflicts: 0, filesChanged: 0, pushed: 0, vaultEmptied: true);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-sync');

      expect(find.text(en.arcaModeVaultEmptied), findsOneWidget);
      expect(find.text(en.arcaModeSynced(0)), findsNothing);
    });

    // P201: the warning says no file was ACCEPTED (each is gone or was left out), not that every file is gone, because the arca's floor
    // also fires when the files were only skipped. The test above reads the key; this one pins the words, in both languages.
    test('the words of the emptied vault warning say "no file accepted", not "every file is gone"', () {
      expect(
        en.arcaModeVaultEmptied,
        'No file of the vault was accepted on this device (each one is gone or was left out), so nothing is syncing. This sync sent, received and removed nothing on your other devices.',
      );
      expect(
        pt.arcaModeVaultEmptied,
        'Nenhum arquivo do cofre foi aceito neste dispositivo (cada um sumiu ou ficou de fora), então nada está sincronizando. Esta sincronização não enviou, não recebeu e não removeu nada nos seus outros dispositivos.',
      );
    });

    testWidgets('a pending newer key is listed with its epoch and the short id', (tester) async {
      _savedHub();
      final backend = FakeBackend(on: true)..epochs = [_epoch(1, _hex1), _epoch(2, _hex2)];
      // The warning is long: on the default 800x600 window the ack button below the list is not built.
      tester.view.physicalSize = const Size(800, 3200);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await _show(tester, backend);

      expect(find.text(en.arcaModeEpochsTitle), findsOneWidget);
      expect(find.text(en.arcaModeEpochItem(1, 'abcdef012345')), findsOneWidget);
      expect(find.text(en.arcaModeEpochItem(2, '001122334455')), findsOneWidget);
      expect(find.byKey(const Key('arca-mode-ack')), findsOneWidget);
    });

    testWidgets('with nothing pending there is no list and no acknowledge button', (tester) async {
      _savedHub();
      await _show(tester, FakeBackend(on: true));

      expect(find.text(en.arcaModeEpochsTitle), findsNothing);
      expect(find.byKey(const Key('arca-mode-ack')), findsNothing);
    });

    testWidgets('acknowledging sends the whole pairs the person saw and says how many were acknowledged', (tester) async {
      _savedHub();
      final backend = FakeBackend(on: true)
        ..epochs = [_epoch(1, _hex1), _epoch(2, _hex2)]
        ..acknowledgeReturns = 2;
      // The resume button (P-49) sits above the list: on the default 800x600 window the ack button would be off screen and the tap would miss.
      tester.view.physicalSize = const Size(800, 3200);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-ack');

      expect(backend.acknowledged, [
        [_epoch(1, _hex1), _epoch(2, _hex2)],
      ]);
      expect(find.text(en.arcaModeEpochsAcknowledged(2)), findsOneWidget);
    });

    testWidgets('when nothing was acknowledged the list is read again and the person is told it changed', (tester) async {
      _savedHub();
      final backend = FakeBackend(on: true)
        ..epochs = [_epoch(1, _hex1)]
        ..acknowledgeReturns = 0;
      tester.view.physicalSize = const Size(800, 3200);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await _show(tester, backend);
      final before = backend.pendingCalls;

      // A cycle brought another epoch in while the person was looking.
      backend.epochs = [_epoch(1, _hex1), _epoch(2, _hex2)];
      await _tap(tester, 'arca-mode-ack');

      expect(find.text(en.arcaModeEpochsChanged), findsOneWidget);
      expect(find.text(en.arcaModeEpochsAcknowledged(0)), findsNothing, reason: '"acknowledged" would be a lie');
      expect(backend.pendingCalls, greaterThan(before));
      expect(find.text(en.arcaModeEpochItem(2, '001122334455')), findsOneWidget, reason: 'the new one is on the screen now');
      // What was sent is what the person was looking at (the first list), never the one read after it.
      expect(backend.acknowledged, [
        [_epoch(1, _hex1)],
      ]);
    });

    // ---------- what the audit of this screen found ----------

    testWidgets('a mode that could not be read is not shown as off, and nothing irreversible is offered', (tester) async {
      _savedHub();
      final backend = FakeBackend()..statusFails = true;
      await _show(tester, backend);

      expect(find.text(en.arcaModeErrOther), findsOneWidget);
      expect(find.text(en.arcaModeStatusOff), findsNothing);
      expect(find.byKey(const Key('arca-mode-enable')), findsNothing, reason: 'it could already be on');
      expect(find.byKey(const Key('arca-mode-sync')), findsNothing);
    });

    testWidgets('newer keys that could not be read are not shown as "nothing pending"', (tester) async {
      _savedHub();
      final backend = FakeBackend(on: true)..epochsFail = true;
      await _show(tester, backend);

      expect(find.text(en.arcaModeStatusOn), findsOneWidget, reason: 'the mode itself was read');
      expect(find.byKey(const Key('arca-mode-epochs-unreadable')), findsOneWidget);
      expect(find.byKey(const Key('arca-mode-sync')), findsOneWidget);
    });

    testWidgets('leaving the "turn on" dialog without answering does not turn it on, and tapping outside does not leave it', (tester) async {
      _savedHub();
      final backend = FakeBackend();
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-enable');
      await tester.tapAt(const Offset(2, 2));
      await _settle(tester);
      expect(find.text(en.arcaModeEnableWarning), findsOneWidget, reason: 'a tap outside is not an answer');

      await _back(tester);
      expect(find.text(en.arcaModeEnableWarning), findsNothing);
      expect(backend.enableCalls, 0);
      expect(find.text(en.arcaModeStatusOff), findsOneWidget);
    });

    testWidgets('leaving the plain-http warning without answering sends nothing, and tapping outside does not leave it', (tester) async {
      _savedHub(tls: false);
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      await _tap(tester, 'arca-mode-sync');
      await tester.tapAt(const Offset(2, 2));
      await _settle(tester);
      expect(find.text(en.arcaModeInsecureTitle), findsOneWidget, reason: 'a tap outside is not an agreement');

      await _back(tester);
      expect(backend.syncCalls, isEmpty, reason: 'no answer is not a yes: the token stays on the phone');
    });

    testWidgets('a second tap while the warning is opening does not stack another dialog', (tester) async {
      _savedHub(tls: false);
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      final onPressed = tester.widget<FilledButton>(find.byKey(const Key('arca-mode-sync'))).onPressed!;
      onPressed();
      onPressed();
      await _settle(tester);

      expect(find.text(en.arcaModeInsecureTitle), findsOneWidget);
      await _tap(tester, 'arca-mode-insecure-no');
      expect(find.text(en.arcaModeInsecureTitle), findsNothing, reason: 'there was only one to close');
    });

    testWidgets('if the hub changed since the person agreed, the warning comes again with the new address', (tester) async {
      _savedHub(tls: false);
      final backend = FakeBackend(on: true);
      await _show(tester, backend);
      await _tap(tester, 'arca-mode-sync');
      await _tap(tester, 'arca-mode-insecure-yes');
      expect(backend.syncCalls.length, 1);

      // Saved again by the Connection screen while this one stayed open.
      final store = ConnectionSettingsStore();
      await store.save(const ConnectionSettings(host: 'other.local', port: 7420, authKey: 'key', deviceName: 'phone', useTls: false));
      await store.saveDeviceToken('other.local', 7420, 'tok-other');
      await _tap(tester, 'arca-mode-sync');

      expect(find.text(en.arcaModeInsecureWarning('http://other.local:7420')), findsOneWidget, reason: 'the agreement was for the other address');
      expect(backend.syncCalls.length, 1, reason: 'nothing was sent to the new address');
    });

    testWidgets('a saved hub with no token for it offers no sync', (tester) async {
      SharedPreferences.setMockInitialValues({'connection.host': 'hub.local', 'connection.port': 7420, 'connection.authKey': 'key', 'connection.useTls': true});
      final backend = FakeBackend(on: true);
      await _show(tester, backend);

      expect(find.text(en.arcaModeNoHub), findsOneWidget);
      expect(find.byKey(const Key('arca-mode-sync')), findsNothing);
    });
  });

  group('the key swap buttons (P-49)', () {
    Future<(FakeBackend, FakePairBackend)> shown(WidgetTester tester, {bool on = true, List<bridge.PendingEpochDto>? epochs}) async {
      _savedHub();
      final backend = FakeBackend(on: on)..epochs = epochs ?? [];
      final pair = FakePairBackend();
      await tester.pumpWidget(testApp(home: ArcaModeScreen(backend: backend, pairBackend: pair)));
      await _settle(tester);
      return (backend, pair);
    }

    testWidgets('with the mode on and a hub, the device can hand the new key to another one, and the screen it opens starts the swap grant', (tester) async {
      final (_, pair) = await shown(tester);

      await _tap(tester, 'arca-mode-swap-grant');
      expect(find.text(en.arcaSwapTitle), findsOneWidget);
      await tester.tap(find.byKey(const Key('arca-pair-start')));
      await _settle(tester);

      expect(pair.startedSwapGrant, [
        {'hubUrl': 'https://hub.local:7420', 'deviceToken': 'tok'},
      ]);
      expect(pair.startedSwapReplace, isEmpty);
    });

    testWidgets('with no newer key epoch pending there is no way to replace this device\'s key', (tester) async {
      await shown(tester);

      expect(find.byKey(const Key('arca-mode-swap-replace')), findsNothing);
    });

    testWidgets('with a newer key epoch pending the device can replace its key', (tester) async {
      await shown(tester, epochs: [_epoch(1, _hex1)]);

      expect(find.byKey(const Key('arca-mode-swap-replace')), findsOneWidget);
    });

    testWidgets('while a newer key is pending this device does not offer to hand over its (old) key', (tester) async {
      await shown(tester, epochs: [_epoch(1, _hex1)]);

      expect(find.byKey(const Key('arca-mode-swap-grant')), findsNothing);
      expect(find.byKey(const Key('arca-mode-swap-replace')), findsOneWidget);
    });

    testWidgets('neither button shows with the mode off', (tester) async {
      await shown(tester, on: false, epochs: [_epoch(1, _hex1)]);

      expect(find.byKey(const Key('arca-mode-swap-grant')), findsNothing);
      expect(find.byKey(const Key('arca-mode-swap-replace')), findsNothing);
    });

    testWidgets('neither button shows without a hub the sync can use', (tester) async {
      SharedPreferences.setMockInitialValues({'connection.host': 'hub.local', 'connection.port': 7420, 'connection.authKey': 'key', 'connection.useTls': true});
      final backend = FakeBackend(on: true)..epochs = [_epoch(1, _hex1)];
      await tester.pumpWidget(testApp(home: ArcaModeScreen(backend: backend, pairBackend: FakePairBackend())));
      await _settle(tester);

      expect(find.byKey(const Key('arca-mode-swap-grant')), findsNothing);
      expect(find.byKey(const Key('arca-mode-swap-replace')), findsNothing);
    });

    testWidgets('replacing reads the newer epochs again at the tap and asks about those, not the ones the screen had', (tester) async {
      final (backend, pair) = await shown(tester, epochs: [_epoch(1, _hex1)]);
      final readsBefore = backend.pendingCalls;
      backend.epochs = [_epoch(2, _hex2)];

      await _tap(tester, 'arca-mode-swap-replace');

      expect(backend.pendingCalls, greaterThan(readsBefore));
      expect(find.text(en.arcaSwapReplaceConfirmTitle), findsOneWidget);
      expect(find.text(en.arcaModeEpochItem(2, epochShortId('manifest/$_hex2'))), findsWidgets);
      // Nothing started on the tap alone.
      expect(pair.startedSwapReplace, isEmpty);
      expect(find.text(en.arcaSwapTitle), findsNothing);
    });

    testWidgets('"not now" on the confirmation changes nothing and opens nothing', (tester) async {
      final (_, pair) = await shown(tester, epochs: [_epoch(1, _hex1)]);

      await _tap(tester, 'arca-mode-swap-replace');
      await _tap(tester, 'arca-mode-swap-no');

      expect(find.text(en.arcaSwapReplaceConfirmTitle), findsNothing);
      expect(find.text(en.arcaSwapTitle), findsNothing);
      expect(pair.startedSwapReplace, isEmpty);
    });

    testWidgets('leaving the confirmation with the back button is not a yes', (tester) async {
      final (_, pair) = await shown(tester, epochs: [_epoch(1, _hex1)]);

      await _tap(tester, 'arca-mode-swap-replace');
      await _back(tester);

      expect(find.text(en.arcaSwapTitle), findsNothing);
      expect(pair.startedSwapReplace, isEmpty);
    });

    testWidgets('"replace the key" on the confirmation opens the swap screen, and only its start button starts the swap replace', (tester) async {
      final (_, pair) = await shown(tester, epochs: [_epoch(1, _hex1)]);

      await _tap(tester, 'arca-mode-swap-replace');
      await _tap(tester, 'arca-mode-swap-yes');
      expect(find.text(en.arcaSwapTitle), findsOneWidget);
      expect(pair.startedSwapReplace, isEmpty, reason: 'the swap starts on the start button, not on the confirmation');
      await tester.tap(find.byKey(const Key('arca-pair-start')));
      await _settle(tester);

      expect(pair.startedSwapReplace, [
        {'hubUrl': 'https://hub.local:7420', 'deviceToken': 'tok', 'deviceId': 'phone-1234'},
      ]);
    });

    testWidgets('if the newer epoch is gone by the tap, it says so and asks nothing', (tester) async {
      final (backend, _) = await shown(tester, epochs: [_epoch(1, _hex1)]);
      backend.epochs = [];

      await _tap(tester, 'arca-mode-swap-replace');

      expect(find.text(en.arcaSwapNothingPending), findsOneWidget);
      expect(find.text(en.arcaSwapReplaceConfirmTitle), findsNothing);
    });

    testWidgets('the confirmation is in the app\'s language', (tester) async {
      _savedHub();
      final backend = FakeBackend(on: true)..epochs = [_epoch(1, _hex1)];
      await tester.pumpWidget(testApp(home: ArcaModeScreen(backend: backend, pairBackend: FakePairBackend()), locale: const Locale('pt')));
      await _settle(tester);

      await _tap(tester, 'arca-mode-swap-replace');

      expect(find.text(pt.arcaSwapReplaceConfirmTitle), findsOneWidget);
      expect(find.text(pt.arcaSwapReplaceConfirmBody), findsOneWidget);
    });
  });

  group('arcaRotationErrorText', () {
    test('has a sentence for every kind, in both languages, and it is translated', () {
      for (final kind in bridge_rot.ArcaRotationErrorKind.values) {
        expect(arcaRotationErrorText(en, kind), isNotEmpty, reason: 'en $kind');
        expect(arcaRotationErrorText(pt, kind), isNotEmpty, reason: 'pt $kind');
        expect(arcaRotationErrorText(pt, kind), isNot(arcaRotationErrorText(en, kind)), reason: '$kind is translated');
      }
    });

    test('tells the kinds apart, so the person is not told the wrong thing', () {
      final texts = bridge_rot.ArcaRotationErrorKind.values.map((k) => arcaRotationErrorText(en, k)).toSet();
      expect(texts.length, bridge_rot.ArcaRotationErrorKind.values.length);
      final resumed = bridge_rot.ArcaRotationErrorKind.values.map((k) => arcaRotationErrorText(en, k, resuming: true)).toSet();
      expect(resumed.length, bridge_rot.ArcaRotationErrorKind.values.length);
    });

    // What a refusal of this attempt says, when the key was made a moment ago (`resuming: false`) and when it is the 24 words typed.
    const refusals = [
      bridge_rot.ArcaRotationErrorKind.sameKey,
      bridge_rot.ArcaRotationErrorKind.busy,
      bridge_rot.ArcaRotationErrorKind.syncFirst,
      bridge_rot.ArcaRotationErrorKind.storageChanged,
      bridge_rot.ArcaRotationErrorKind.needsRepair,
      bridge_rot.ArcaRotationErrorKind.newerEpoch,
    ];

    // P220 (9a): the swap buttons have "new key" in their names; naming a button is not telling the person to MAKE a key.
    String advice(AppLocalizations l, String text) => text.replaceAll(l.arcaSwapGrantOpen, '').replaceAll(l.arcaSwapReplaceOpen, '').toLowerCase();

    test('the warning of a waiting key says to replace the key, and to check before acknowledging a change you do not recognise', () {
      // A change of THIS phone that stopped half way is in the list too, and only its own 24 words finish it: that case comes first.
      // A notice, not a fact: it may be this phone's own change, or forged.
      expect(en.arcaModeEpochsIntro, startsWith('There is a notice of a newer key for this vault. Until you decide,'));
      expect(pt.arcaModeEpochsIntro, startsWith('Há um aviso de chave mais nova para este cofre. Até você decidir,'));
      expect(en.arcaModeEpochsIntro, endsWith('If you created a new key on this phone and the change stopped half way, use “${en.arcaRotationResumeOpen}” and do not acknowledge it. If it was on another device of yours or one you trust, use “${en.arcaSwapReplaceOpen}”. If you do not recognise the change, check before you acknowledge it.'));
      expect(pt.arcaModeEpochsIntro, endsWith('Se você criou uma chave nova neste celular e a troca parou no meio, use “${pt.arcaRotationResumeOpen}” e não a reconheça. Se foi em outro dispositivo seu ou de confiança, use “${pt.arcaSwapReplaceOpen}”. Se você não reconhece a troca, confira antes de reconhecer.'));
    });

    test('only a key that is the one in use is told to get a new key: the other refusals are not cured by one', () {
      // `failed` is not here: it says "do not make a new key", which is the opposite advice and already right.
      for (final kind in [...refusals, bridge_rot.ArcaRotationErrorKind.classEmptied]) {
        final onlyTheKeyInUse = kind == bridge_rot.ArcaRotationErrorKind.sameKey;
        for (final resuming in [false, true]) {
          expect(advice(en, arcaRotationErrorText(en, kind, resuming: resuming)).contains('new key'), onlyTheKeyInUse, reason: 'en $kind: ${arcaRotationErrorText(en, kind, resuming: resuming)}');
          expect(advice(pt, arcaRotationErrorText(pt, kind, resuming: resuming)).contains('chave nova'), onlyTheKeyInUse, reason: 'pt $kind: ${arcaRotationErrorText(pt, kind, resuming: resuming)}');
        }
      }
    });

    test('on a resume a refusal says what THIS attempt did, and that an earlier one may have published the key: never "discarded"', () {
      // `newerEpoch` is not here: on a resume it proves that the phrase is NOT the one an earlier attempt published (that one would
      // have been adopted), so it has its own text (below).
      for (final kind in refusals.where((k) => k != bridge_rot.ArcaRotationErrorKind.newerEpoch)) {
        final text = arcaRotationErrorText(en, kind, resuming: true);
        expect(text, contains('this attempt'), reason: '$kind: $text');
        expect(text, contains('earlier attempt'), reason: '$kind: $text');
        expect(text, contains('24 words'), reason: '$kind: $text');
        expect(text.toLowerCase(), isNot(contains('discarded')), reason: '$kind: $text');
        final textPt = arcaRotationErrorText(pt, kind, resuming: true);
        expect(textPt, contains('nesta tentativa'), reason: '$kind: $textPt');
        expect(textPt, contains('tentativa anterior'), reason: '$kind: $textPt');
        expect(textPt.toLowerCase(), isNot(contains('descartada')), reason: '$kind: $textPt');
      }
    });

    test('when the key was just made, a refusal says it was discarded, and that is the only thing that changes with the context', () {
      for (final kind in refusals) {
        expect(arcaRotationErrorText(en, kind), contains('discarded'), reason: '$kind');
        expect(arcaRotationErrorText(pt, kind), contains('descartada'), reason: '$kind');
        expect(arcaRotationErrorText(en, kind), isNot(arcaRotationErrorText(en, kind, resuming: true)), reason: '$kind');
      }
    });

    test('an emptied class says to put the files back and type the SAME 24 words, in both contexts, and never to make another key', () {
      for (final resuming in [false, true]) {
        final text = arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.classEmptied, resuming: resuming);
        expect(text, contains('SAME 24 words'), reason: text);
        expect(text.toLowerCase(), contains('put'), reason: text);
        expect(text.toLowerCase(), isNot(contains('new key')), reason: text);
        final textPt = arcaRotationErrorText(pt, bridge_rot.ArcaRotationErrorKind.classEmptied, resuming: resuming);
        expect(textPt, contains('MESMAS 24 palavras'), reason: textPt);
        expect(textPt.toLowerCase(), isNot(contains('chave nova')), reason: textPt);
      }
    });

    test('nothing to resume, on typed words: nothing was written, the words complete nothing, pair or make a new key, and never "type the same 24 words again"', () {
      final text = arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.nothingToResume, resuming: true);
      expect(text, contains('Nothing was written'), reason: text);
      expect(text, contains('nothing to resume'), reason: text);
      expect(text, contains('complete nothing here'), reason: text);
      // The buttons it names are the ones on the screen the person came from (the labels are read from the app, not copied).
      expect(text, contains('"${en.arcaSwapReplaceOpen}"'), reason: text);
      expect(text, contains('"${en.arcaRotationOpen}"'), reason: text);
      expect(text, contains('do not accept it'), reason: 'the epoch of a stored object is not authenticated: ${text}');
      expect(text.toLowerCase(), isNot(contains('same 24 words')), reason: text);
      expect(text.toLowerCase(), isNot(contains('sync state')), reason: 'it is not the repair text');
      final textPt = arcaRotationErrorText(pt, bridge_rot.ArcaRotationErrorKind.nothingToResume, resuming: true);
      expect(textPt, contains('Nada foi gravado'), reason: textPt);
      expect(textPt, contains('não há o que retomar'), reason: textPt);
      expect(textPt, contains('não completam nada aqui'), reason: textPt);
      expect(textPt, contains('"${pt.arcaSwapReplaceOpen}"'), reason: textPt);
      expect(textPt, contains('"${pt.arcaRotationOpen}"'), reason: textPt);
      expect(textPt, contains('não a aceite'), reason: textPt);
      expect(textPt, isNot(contains('mesmas 24 palavras')), reason: textPt);
    });

    test('nothing to resume, on a key just made: no key was published and it was discarded, so the way on is a new key', () {
      final text = arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.nothingToResume);
      expect(text, contains('No key was published'), reason: text);
      expect(text, isNot(contains('Nothing was written')), reason: 'what the first try wrote before it stopped is not known to the phone: $text');
      expect(text, contains('discarded'), reason: text);
      expect(text, contains('new key'), reason: text);
      expect(text, isNot(contains('nothing to resume')), reason: 'that is the text of typed words');
      final textPt = arcaRotationErrorText(pt, bridge_rot.ArcaRotationErrorKind.nothingToResume);
      expect(textPt, contains('Nenhuma chave foi publicada'), reason: textPt);
      expect(textPt, isNot(contains('Nada foi gravado')), reason: textPt);
      expect(textPt, contains('descartada'), reason: textPt);
      expect(textPt, contains('chave nova'), reason: textPt);
      expect(textPt, isNot(contains('não há o que retomar')), reason: textPt);
    });

    test('an emptied class names the class that can be the logins, asks for ALL the files that were not meant to be deleted (one is only the minimum) and never a whole old backup, and gives the way out of who emptied it on purpose', () {
      final text = arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.classEmptied);
      expect(text, contains('logins'), reason: text);
      expect(text, contains('ALL the files of that class that you did not mean to delete'), reason: text);
      expect(text, contains('One file is only the minimum the program demands'), reason: text);
      expect(text, contains('published as removed on every device'), reason: text);
      expect(text, isNot(contains('ONE file')), reason: 'one file is not the advice: it is the minimum');
      expect(text, contains('NEVER an old backup'), reason: text);
      expect(text, contains('on purpose'), reason: text);
      expect(text, contains('only then delete it and sync'), reason: text);
      final textPt = arcaRotationErrorText(pt, bridge_rot.ArcaRotationErrorKind.classEmptied);
      expect(textPt, contains('logins'), reason: textPt);
      expect(textPt, contains('TODOS os arquivos dessa classe que você não quis apagar'), reason: textPt);
      expect(textPt, contains('Um arquivo é só o mínimo que o programa exige'), reason: textPt);
      expect(textPt, contains('publicado como removido em todos os dispositivos'), reason: textPt);
      expect(textPt, isNot(contains('UM arquivo')), reason: textPt);
      expect(textPt, contains('NUNCA um backup antigo'), reason: textPt);
      expect(textPt, contains('de propósito'), reason: textPt);
      expect(textPt, contains('só então apague e sincronize'), reason: textPt);
    });

    test('a newer epoch on a resume says the phrase MAY not be the one of the change that stopped (a forged object gives the same error), never that an earlier attempt published it', () {
      final text = arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.newerEpoch, resuming: true);
      expect(text, contains('may not be the ones of the change that stopped'), reason: text);
      expect(text, contains('forged object of a newer epoch causes the same error'), reason: text);
      expect(text, isNot(contains('are not those of the change')), reason: 'it is not proof');
      expect(text, contains('24 words'), reason: text);
      for (final forbidden in ['earlier attempt', 'discarded', 'new key']) {
        expect(advice(en, text), isNot(contains(forbidden)), reason: text);
      }
      final textPt = arcaRotationErrorText(pt, bridge_rot.ArcaRotationErrorKind.newerEpoch, resuming: true);
      expect(textPt, contains('podem não ser as da troca que parou'), reason: textPt);
      expect(textPt, contains('objeto forjado de uma época mais nova causa o mesmo erro'), reason: textPt);
      expect(textPt, isNot(contains('não são as da troca')), reason: textPt);
      for (final forbidden in ['tentativa anterior', 'descartada', 'chave nova']) {
        expect(advice(pt, textPt), isNot(contains(forbidden)), reason: textPt);
      }
    });

    test('a newer epoch, in both contexts, warns that an epoch is not authenticated and not to accept the one of a change of this device that stopped', () {
      for (final resuming in [false, true]) {
        final text = arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.newerEpoch, resuming: resuming);
        expect(text, contains('not authenticated'), reason: text);
        expect(text, contains('anyone who holds the old key can forge one'), reason: text);
        expect(text, contains('do not accept its epoch'), reason: text);
        final textPt = arcaRotationErrorText(pt, bridge_rot.ArcaRotationErrorKind.newerEpoch, resuming: resuming);
        expect(textPt, contains('não é autenticada'), reason: textPt);
        expect(textPt, contains('não aceite a época dela'), reason: textPt);
      }
    });

    test('a newer epoch gives the advice in the order of the engine: replace the key if you trust it, on both devices; if you do not recognise it, look at the pending changes and only then accept them', () {
      // Accepting (acknowledging) a legitimate epoch hides the real rotation, and the swap then finds nothing newer.
      for (final resuming in [false, true]) {
        // The trailing space is on purpose: the next sentence must not be glued to this one.
        final enSwap = 'use “${en.arcaSwapReplaceOpen}” on this device, and on the device that changed the key choose “${en.arcaSwapGrantOpen}”. ';
        final ptSwap = 'use “${pt.arcaSwapReplaceOpen}” neste dispositivo e, no dispositivo que trocou a chave, escolha “${pt.arcaSwapGrantOpen}”. ';
        for (final (text, trust, unknown, look, then) in [
          (arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.newerEpoch, resuming: resuming), enSwap, 'If you do not recognise it', 'at the pending key changes first', 'only then accept them'),
          (arcaRotationErrorText(pt, bridge_rot.ArcaRotationErrorKind.newerEpoch, resuming: resuming), ptSwap, 'Se você não reconhece a troca', 'veja primeiro as trocas de chave pendentes', 'só então aceite-as'),
        ]) {
          for (final needle in [trust, unknown, look, then]) {
            expect(text, contains(needle), reason: '$resuming: $text');
          }
          expect(text.indexOf(trust), lessThan(text.indexOf(unknown)), reason: text);
          expect(text.indexOf(unknown), lessThan(text.indexOf(look)), reason: text);
          expect(text.indexOf(look), lessThan(text.indexOf(then)), reason: text);
          expect(text, isNot(contains('only if you recognise')), reason: 'the inverted advice');
          expect(text, isNot(contains('só se você reconhecer')), reason: 'the inverted advice');
        }
      }
    });

    test('the key in use, on a resume, also points at a change that stopped with ANOTHER phrase: a new key meets the epoch already published', () {
      final text = arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.sameKey, resuming: true);
      expect(text, contains('ANOTHER phrase'), reason: text);
      expect(text, contains('a new key meets the epoch already published'), reason: text);
      final textPt = arcaRotationErrorText(pt, bridge_rot.ArcaRotationErrorKind.sameKey, resuming: true);
      expect(textPt, contains('OUTRA frase'), reason: textPt);
      expect(textPt, contains('uma chave nova bate na época já publicada'), reason: textPt);
    });

    test('the refusals about the storage and the arca state say not to delete the state files to get around them', () {
      for (final kind in [bridge_rot.ArcaRotationErrorKind.storageChanged, bridge_rot.ArcaRotationErrorKind.needsRepair]) {
        for (final resuming in [false, true]) {
          expect(arcaRotationErrorText(en, kind, resuming: resuming), contains('Do not delete the sync state files to get around it'), reason: '$kind');
          expect(arcaRotationErrorText(pt, kind, resuming: resuming), contains('Não apague os arquivos de estado'), reason: '$kind');
        }
      }
    });

    test('a busy vault names the program that holds it and not a vault that could not be opened (that is another kind)', () {
      final text = arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.busy);
      expect(text, contains("using the vault's folder or the sync state"), reason: text);
      expect(text, isNot(contains('could not be opened')), reason: text);
    });
  });

  group('the key rotation (P-49)', () {
    // The rotation screen asks Android to protect the window (`secure_window` channel) before it shows the words. A real platform call
    // does not finish inside a widget test, so the channel is answered here; what is asked of it is tested in `arca_rotation_screen_test.dart`.
    setUp(() {
      TestWidgetsFlutterBinding.ensureInitialized();
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(const MethodChannel(secureWindowChannelName), (call) async => null);
    });
    tearDown(() => TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(const MethodChannel(secureWindowChannelName), null));

    // The phrase and the three fields are taller than the default test window: a tall one keeps everything built and tappable.
    Future<FakeBackend> shown(WidgetTester tester, {bool on = true, List<bridge.PendingEpochDto>? epochs, Locale locale = const Locale('en')}) async {
      tester.view.physicalSize = const Size(800, 3200);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      _savedHub();
      final backend = FakeBackend(on: on)..epochs = epochs ?? [];
      await tester.pumpWidget(testApp(home: ArcaModeScreen(backend: backend, pairBackend: FakePairBackend()), locale: locale));
      await _settle(tester);
      return backend;
    }

    // Longer than `_settle`: a route has to finish its transition.
    Future<void> settleRoute(WidgetTester tester) async {
      for (var i = 0; i < 10; i++) {
        await tester.pump(const Duration(milliseconds: 100));
      }
    }

    Future<void> tapRoute(WidgetTester tester, String key) async {
      await tester.tap(find.byKey(Key(key)));
      await settleRoute(tester);
    }

    // The person types: a character at a time (the fields refuse a block that arrives at once, see below).
    Future<void> typeInto(WidgetTester tester, String key, String text) async {
      for (var i = 1; i <= text.length; i++) {
        await tester.enterText(find.byKey(Key(key)), text.substring(0, i));
      }
      await tester.pump();
    }

    /// The words the screen asks for, read off what the fake showed.
    List<String> asked(FakeBackend backend) => [for (final position in backend.rotationStart.positions) backend.rotationStart.phrase[position - 1]];

    Future<void> openAndBegin(WidgetTester tester, FakeBackend backend) async {
      await tapRoute(tester, 'arca-mode-rotate');
      await tapRoute(tester, 'arca-rotation-begin');
    }

    Future<void> fillAndDeclare(WidgetTester tester, FakeBackend backend, {bool declare = true}) async {
      final words = asked(backend);
      for (var i = 0; i < words.length; i++) {
        await typeInto(tester, 'arca-rotation-word-$i', words[i]);
      }
      if (declare) await tapRoute(tester, 'arca-rotation-revoked');
    }

    testWidgets('with the mode on, a hub and no newer key pending, the device can start a rotation', (tester) async {
      await shown(tester);

      expect(find.byKey(const Key('arca-mode-rotate')), findsOneWidget);
    });

    testWidgets('no way to rotate with the mode off, without a usable hub, or while a newer key is pending', (tester) async {
      // A fresh tree before each turn: the same screen type at the root keeps the state (and the backend) of the last turn, and a
      // `findsNothing` on a screen that was not rebuilt proves nothing. Each turn also checks that it is the state it claims to be.
      await shown(tester, on: false);
      expect(find.byKey(const Key('arca-mode-enable')), findsOneWidget, reason: 'premise: the mode is off');
      expect(find.byKey(const Key('arca-mode-rotate')), findsNothing, reason: 'mode off');

      await tester.pumpWidget(const SizedBox());
      await shown(tester, epochs: [_epoch(1, _hex1)]);
      expect(find.byKey(const Key('arca-mode-swap-replace')), findsOneWidget, reason: 'premise: the newer key is listed and the mode is on');
      expect(find.byKey(const Key('arca-mode-rotate')), findsNothing, reason: 'this device holds the old key: it is the one that must replace it');

      await tester.pumpWidget(const SizedBox());
      SharedPreferences.setMockInitialValues({'connection.host': 'hub.local', 'connection.port': 7420, 'connection.authKey': 'key', 'connection.useTls': true});
      final backend = FakeBackend(on: true);
      await tester.pumpWidget(testApp(home: ArcaModeScreen(backend: backend, pairBackend: FakePairBackend())));
      await _settle(tester);
      expect(find.byKey(const Key('arca-mode-enable')), findsNothing, reason: 'premise: the mode is on');
      expect(find.byKey(const Key('arca-mode-sync')), findsNothing, reason: 'premise: there is no usable hub');
      expect(find.byKey(const Key('arca-mode-rotate')), findsNothing, reason: 'no token for the hub');
    });

    testWidgets('a key change that stopped after publishing is resumed from its own button, shown only while a newer key is pending', (tester) async {
      await shown(tester);
      expect(find.byKey(const Key('arca-mode-rotate-resume')), findsNothing, reason: 'nothing pending: there is no stopped change to resume');

      // A fresh tree each time: the same screen type at the root would keep the state (and the backend) of the last turn.
      await tester.pumpWidget(const SizedBox());
      await shown(tester, epochs: [_epoch(1, _hex1)]);
      expect(find.byKey(const Key('arca-mode-rotate-resume')), findsOneWidget);
      expect(find.byKey(const Key('arca-mode-rotate')), findsNothing, reason: 'a NEW key meets the pending epoch: still hidden');

      await tester.pumpWidget(const SizedBox());
      await shown(tester, on: false, epochs: [_epoch(1, _hex1)]);
      expect(find.byKey(const Key('arca-mode-rotate-resume')), findsNothing, reason: 'mode off');
    });

    testWidgets('the resume button opens the rotation screen already asking for the 24 words, and generates nothing', (tester) async {
      final backend = await shown(tester, epochs: [_epoch(1, _hex1)]);

      await tapRoute(tester, 'arca-mode-rotate-resume');

      expect(find.byKey(const Key('arca-rotation-resume-field')), findsOneWidget);
      expect(find.byKey(const Key('arca-rotation-begin')), findsNothing, reason: 'it did not go through the idle step');
      expect(backend.beginCalls, 0);
    });

    testWidgets('there is no resume button without a usable hub, even with a newer key pending', (tester) async {
      SharedPreferences.setMockInitialValues({'connection.host': 'hub.local', 'connection.port': 7420, 'connection.authKey': 'key', 'connection.useTls': true});
      final backend = FakeBackend(on: true)..epochs = [_epoch(1, _hex1)];
      tester.view.physicalSize = const Size(800, 3200);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(testApp(home: ArcaModeScreen(backend: backend, pairBackend: FakePairBackend())));
      await _settle(tester);

      expect(find.byKey(const Key('arca-mode-ack')), findsOneWidget, reason: 'premise: the pending key is listed');
      expect(find.byKey(const Key('arca-mode-rotate-resume')), findsNothing);
    });

    testWidgets('cancelling on a screen opened straight on "resume" leaves it, instead of showing a "make the key" that would be refused', (tester) async {
      await shown(tester, epochs: [_epoch(1, _hex1)]);
      await tapRoute(tester, 'arca-mode-rotate-resume');
      expect(find.byKey(const Key('arca-rotation-resume-field')), findsOneWidget, reason: 'premise');

      await tapRoute(tester, 'arca-rotation-cancel');

      expect(find.byKey(const Key('arca-rotation-resume-field')), findsNothing);
      expect(find.byKey(const Key('arca-rotation-begin')), findsNothing);
      expect(find.byKey(const Key('arca-mode-rotate-resume')), findsOneWidget, reason: 'back on the Arca screen');
    });

    testWidgets('opening the screen generates nothing: the key is made only on "begin"', (tester) async {
      final backend = await shown(tester);

      await tapRoute(tester, 'arca-mode-rotate');

      expect(backend.beginCalls, 0);
      expect(find.byKey(const Key('arca-rotation-begin')), findsOneWidget);
      expect(find.text('word01'), findsNothing);
    });

    testWidgets('begin shows the 24 words once, numbered, with a warning about screenshots, and asks for exactly 3 words', (tester) async {
      final backend = await shown(tester);

      await openAndBegin(tester, backend);

      expect(backend.beginCalls, 1);
      for (var i = 1; i <= 24; i++) {
        expect(find.text('$i. word${i.toString().padLeft(2, '0')}'), findsOneWidget, reason: 'word $i');
      }
      expect(find.byKey(const Key('arca-rotation-capture-warning')), findsOneWidget);
      expect(find.byKey(const Key('arca-rotation-word-0')), findsOneWidget);
      expect(find.byKey(const Key('arca-rotation-word-1')), findsOneWidget);
      expect(find.byKey(const Key('arca-rotation-word-2')), findsOneWidget);
      expect(find.byKey(const Key('arca-rotation-word-3')), findsNothing);
    });

    testWidgets('a double tap on begin asks the bridge for one key', (tester) async {
      final backend = await shown(tester);
      await tapRoute(tester, 'arca-mode-rotate');

      final onPressed = tester.widget<FilledButton>(find.byKey(const Key('arca-rotation-begin'))).onPressed!;
      onPressed();
      onPressed();
      await settleRoute(tester);

      expect(backend.beginCalls, 1);
    });

    testWidgets('a refusal to begin says why in the app\'s words, never the English detail, and shows no phrase', (tester) async {
      final backend = await shown(tester);
      backend.beginFailure = _rotationFailure(bridge_rot.ArcaRotationErrorKind.notInArcaMode);
      await tapRoute(tester, 'arca-mode-rotate');

      await tapRoute(tester, 'arca-rotation-begin');

      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.notInArcaMode)), findsOneWidget);
      expect(find.textContaining('SECRET'), findsNothing);
      expect(find.text('1. word01'), findsNothing);
    });

    testWidgets('the confirm button stays off until the lost device\'s token is declared revoked and all three words are typed', (tester) async {
      final backend = await shown(tester);
      await openAndBegin(tester, backend);
      bool enabled() => tester.widget<FilledButton>(find.byKey(const Key('arca-rotation-confirm'))).onPressed != null;
      expect(enabled(), isFalse, reason: 'nothing typed, nothing declared');

      await fillAndDeclare(tester, backend, declare: false);
      expect(enabled(), isFalse, reason: 'words typed but not declared');

      await tapRoute(tester, 'arca-rotation-revoked');
      expect(enabled(), isTrue);

      await tester.enterText(find.byKey(const Key('arca-rotation-word-1')), '');
      await tester.pump();
      expect(enabled(), isFalse, reason: 'a word was erased');
    });

    testWidgets('the word fields take only typing: no paste, no suggestions, no autofill, and a block that arrives at once is refused', (tester) async {
      final backend = await shown(tester);
      await openAndBegin(tester, backend);

      final field = tester.widget<TextField>(find.byKey(const Key('arca-rotation-word-0')));
      expect(field.enableSuggestions, isFalse);
      expect(field.autocorrect, isFalse);
      expect(field.enableInteractiveSelection, isFalse);
      expect(field.enableIMEPersonalizedLearning, isFalse);
      await tester.enterText(find.byKey(const Key('arca-rotation-word-0')), 'word03');
      expect(tester.widget<TextField>(find.byKey(const Key('arca-rotation-word-0'))).controller!.text, isEmpty, reason: 'six characters at once is a paste, not typing');
    });

    testWidgets('confirm asks first: "not now" and the back button are not a yes, and nothing is sent', (tester) async {
      final backend = await shown(tester);
      await openAndBegin(tester, backend);
      await fillAndDeclare(tester, backend);

      await tapRoute(tester, 'arca-rotation-confirm');
      expect(find.byKey(const Key('arca-rotation-confirm-yes')), findsOneWidget);
      await tapRoute(tester, 'arca-rotation-confirm-no');
      expect(backend.confirmed, isEmpty);

      await tapRoute(tester, 'arca-rotation-confirm');
      await _back(tester);
      expect(backend.confirmed, isEmpty);
      expect(find.byKey(const Key('arca-rotation-confirm-yes')), findsNothing);
      expect(find.text('1. word01'), findsOneWidget, reason: 'the phrase is still there to write down');
    });

    testWidgets('a "yes" confirms with the typed words and the declaration, closes the screen, and syncs with the saved hub so the new epoch goes out', (tester) async {
      final backend = await shown(tester);
      await openAndBegin(tester, backend);
      await fillAndDeclare(tester, backend);

      await tapRoute(tester, 'arca-rotation-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(backend.confirmed.length, 1);
      expect(backend.confirmed.single.typedWords, asked(backend));
      expect(backend.confirmed.single.revokedOnHub, isTrue);
      expect(find.byKey(const Key('arca-rotation-begin')), findsNothing, reason: 'back on the Arca mode screen');
      expect(find.text('1. word01'), findsNothing, reason: 'the phrase is gone with the screen');
      expect(backend.syncCalls, [
        {'hubUrl': 'https://hub.local:7420', 'deviceToken': 'tok', 'allowInsecureHttp': false},
      ]);
    });

    testWidgets('a wrong word: the error is shown, the phrase is gone, nothing is synced, and the person must begin again with a new key', (tester) async {
      final backend = await shown(tester);
      backend.confirmFailure = _rotationFailure(bridge_rot.ArcaRotationErrorKind.wordMismatch);
      await openAndBegin(tester, backend);
      await fillAndDeclare(tester, backend);

      await tapRoute(tester, 'arca-rotation-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.wordMismatch)), findsOneWidget);
      expect(find.text('1. word01'), findsNothing, reason: 'the key was dropped, so its phrase must not stay on screen');
      expect(find.byKey(const Key('arca-rotation-begin')), findsOneWidget);
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('a failure that may have written something opens "resume" with the same phrase to type, and does not make a new key', (tester) async {
      final backend = await shown(tester);
      backend.confirmFailure = _rotationFailure(bridge_rot.ArcaRotationErrorKind.failed);
      await openAndBegin(tester, backend);
      await fillAndDeclare(tester, backend);

      await tapRoute(tester, 'arca-rotation-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(find.byKey(const Key('arca-rotation-resume-field')), findsOneWidget);
      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.failed)), findsOneWidget);
      expect(find.byKey(const Key('arca-rotation-begin')), findsNothing, reason: 'a new key would not finish the stopped rotation');
      expect(backend.beginCalls, 1);
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('an emptied class is a stop: it opens "resume" for the same phrase, says to put the files back, and does not make a new key', (tester) async {
      final backend = await shown(tester);
      backend.confirmFailure = _rotationFailure(bridge_rot.ArcaRotationErrorKind.classEmptied);
      await openAndBegin(tester, backend);
      await fillAndDeclare(tester, backend);

      await tapRoute(tester, 'arca-rotation-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(find.byKey(const Key('arca-rotation-resume-field')), findsOneWidget);
      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.classEmptied)), findsOneWidget);
      expect(find.byKey(const Key('arca-rotation-begin')), findsNothing, reason: 'another key would meet the epoch already published');
      expect(backend.beginCalls, 1);
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('resuming: a refusal says nothing was written by this attempt (an earlier one may have published the key) and keeps the 24 words', (tester) async {
      final backend = await shown(tester);
      backend.confirmFailure = _rotationFailure(bridge_rot.ArcaRotationErrorKind.busy);
      await tapRoute(tester, 'arca-mode-rotate');
      await tapRoute(tester, 'arca-rotation-resume-open');

      await typeInto(tester, 'arca-rotation-resume-field', backend.rotationStart.phrase.join(' '));
      await tapRoute(tester, 'arca-rotation-revoked');
      await tapRoute(tester, 'arca-rotation-resume-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.busy, resuming: true)), findsOneWidget);
      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.busy)), findsNothing, reason: 'the "discarded" text is for a key just made');
      expect(find.byKey(const Key('arca-rotation-resume-field')), findsOneWidget);
      expect(tester.widget<TextField>(find.byKey(const Key('arca-rotation-resume-field'))).controller!.text, backend.rotationStart.phrase.join(' '), reason: 'the 24 words stay to be tried again');
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('resuming from the pending-key button: nothing to resume says the words complete nothing, keeps them, and syncs nothing', (tester) async {
      final backend = await shown(tester, epochs: [_epoch(1, _hex1)]);
      backend.confirmFailure = _rotationFailure(bridge_rot.ArcaRotationErrorKind.nothingToResume);
      await tapRoute(tester, 'arca-mode-rotate-resume');

      await typeInto(tester, 'arca-rotation-resume-field', backend.rotationStart.phrase.join(' '));
      await tapRoute(tester, 'arca-rotation-revoked');
      await tapRoute(tester, 'arca-rotation-resume-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.nothingToResume, resuming: true)), findsOneWidget);
      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.nothingToResume)), findsNothing, reason: 'the "discarded" text is for a key just made');
      expect(find.byKey(const Key('arca-rotation-resume-field')), findsOneWidget);
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('resuming: a newer epoch says the phrase is not the one of the change that stopped, and keeps the words to be fixed', (tester) async {
      final backend = await shown(tester);
      backend.confirmFailure = _rotationFailure(bridge_rot.ArcaRotationErrorKind.newerEpoch);
      await tapRoute(tester, 'arca-mode-rotate');
      await tapRoute(tester, 'arca-rotation-resume-open');

      await typeInto(tester, 'arca-rotation-resume-field', backend.rotationStart.phrase.join(' '));
      await tapRoute(tester, 'arca-rotation-revoked');
      await tapRoute(tester, 'arca-rotation-resume-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.newerEpoch, resuming: true)), findsOneWidget);
      expect(find.textContaining('earlier attempt'), findsNothing, reason: 'a newer epoch proves the phrase is not the published one');
      expect(find.byKey(const Key('arca-rotation-resume-field')), findsOneWidget);
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('resuming: the 24 words typed are resumed and confirmed with no words asked back, then the screen closes and syncs', (tester) async {
      final backend = await shown(tester);
      await tapRoute(tester, 'arca-mode-rotate');
      await tapRoute(tester, 'arca-rotation-resume-open');
      final phrase = backend.rotationStart.phrase.join(' ');

      await typeInto(tester, 'arca-rotation-resume-field', phrase);
      await tapRoute(tester, 'arca-rotation-revoked');
      await tapRoute(tester, 'arca-rotation-resume-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(backend.resumed, [phrase]);
      expect(backend.confirmed.length, 1);
      expect(backend.confirmed.single.typedWords, isEmpty, reason: 'a resume asks no words back');
      expect(backend.confirmed.single.revokedOnHub, isTrue);
      expect(backend.syncCalls.length, 1);
    });

    testWidgets('resuming: an error that is not the bridge\'s own during the confirm may have written something, so it never says "nothing was changed"', (tester) async {
      final backend = await shown(tester);
      backend.confirmCrash = StateError('channel closed');
      await tapRoute(tester, 'arca-mode-rotate');
      await tapRoute(tester, 'arca-rotation-resume-open');

      await typeInto(tester, 'arca-rotation-resume-field', backend.rotationStart.phrase.join(' '));
      await tapRoute(tester, 'arca-rotation-revoked');
      await tapRoute(tester, 'arca-rotation-resume-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.failed)), findsOneWidget);
      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.other)), findsNothing);
      expect(find.byKey(const Key('arca-rotation-resume-field')), findsOneWidget, reason: 'the same 24 words stay to be tried again');
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('the resume field takes only typing too, and a phrase the bridge refuses is told as such and confirms nothing', (tester) async {
      final backend = await shown(tester);
      backend.resumeFailure = _rotationFailure(bridge_rot.ArcaRotationErrorKind.badPhrase);
      await tapRoute(tester, 'arca-mode-rotate');
      await tapRoute(tester, 'arca-rotation-resume-open');

      await tester.enterText(find.byKey(const Key('arca-rotation-resume-field')), backend.rotationStart.phrase.join(' '));
      expect(tester.widget<TextField>(find.byKey(const Key('arca-rotation-resume-field'))).controller!.text, isEmpty, reason: 'a pasted block is refused');

      await typeInto(tester, 'arca-rotation-resume-field', 'not a valid phrase');
      await tapRoute(tester, 'arca-rotation-revoked');
      await tapRoute(tester, 'arca-rotation-resume-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.badPhrase)), findsOneWidget);
      expect(backend.confirmed, isEmpty);
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('every other failure shows its own sentence and never the English detail', (tester) async {
      // `other` is not here: the bridge never answers it to a confirm, so on a confirm it is the unknown, and the screen treats it as `failed`.
      // The refusals (`sameKey`, `busy`, `syncFirst`, `storageChanged`, `needsRepair`, `newerEpoch`) come before the first write: the phrase is
      // spent, "resume" would be wrong (nothing was written).
      for (final kind in [
        bridge_rot.ArcaRotationErrorKind.notDeclared,
        bridge_rot.ArcaRotationErrorKind.noRotation,
        bridge_rot.ArcaRotationErrorKind.sameKey,
        bridge_rot.ArcaRotationErrorKind.busy,
        bridge_rot.ArcaRotationErrorKind.syncFirst,
        bridge_rot.ArcaRotationErrorKind.storageChanged,
        bridge_rot.ArcaRotationErrorKind.needsRepair,
        bridge_rot.ArcaRotationErrorKind.nothingToResume,
        bridge_rot.ArcaRotationErrorKind.newerEpoch,
      ]) {
        // A fresh tree: the screen of the last turn must not stay open on top of the next one.
        await tester.pumpWidget(const SizedBox());
        final backend = await shown(tester);
        backend.confirmFailure = _rotationFailure(kind);
        await openAndBegin(tester, backend);
        await fillAndDeclare(tester, backend);

        await tapRoute(tester, 'arca-rotation-confirm');
        await tapRoute(tester, 'arca-rotation-confirm-yes');

        expect(find.text(arcaRotationErrorText(en, kind)), findsOneWidget, reason: '$kind');
        expect(find.textContaining('SECRET'), findsNothing, reason: '$kind');
        expect(backend.syncCalls, isEmpty, reason: '$kind');
      }
    });

    testWidgets('an error that is not the bridge\'s own during the confirm may have written something: it opens "resume", never "begin again"', (tester) async {
      final backend = await shown(tester);
      backend.confirmCrash = StateError('channel closed');
      await openAndBegin(tester, backend);
      await fillAndDeclare(tester, backend);

      await tapRoute(tester, 'arca-rotation-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');

      expect(find.byKey(const Key('arca-rotation-resume-field')), findsOneWidget);
      expect(find.text(arcaRotationErrorText(en, bridge_rot.ArcaRotationErrorKind.failed)), findsOneWidget);
      expect(find.byKey(const Key('arca-rotation-begin')), findsNothing);
      expect(backend.syncCalls, isEmpty);
    });

    testWidgets('the back button does nothing while the confirm is in flight, and the sync still runs when it ends', (tester) async {
      final backend = await shown(tester);
      backend.confirmGate = Completer<void>();
      await openAndBegin(tester, backend);
      await fillAndDeclare(tester, backend);
      await tapRoute(tester, 'arca-rotation-confirm');
      await tapRoute(tester, 'arca-rotation-confirm-yes');
      final cancelsBefore = backend.cancelCalls;

      await _back(tester);
      await settleRoute(tester);
      expect(find.byKey(const Key('arca-rotation-capture-warning')), findsOneWidget, reason: 'still on the rotation screen');
      expect(backend.cancelCalls, cancelsBefore, reason: 'nothing was dropped under the confirm');

      backend.confirmGate!.complete();
      await settleRoute(tester);
      expect(backend.syncCalls.length, 1);
    });

    testWidgets('with the newer epochs unreadable there is no way to rotate: an empty list may only be a list that was not read', (tester) async {
      _savedHub();
      final backend = FakeBackend(on: true)..epochsFail = true;
      await tester.pumpWidget(testApp(home: ArcaModeScreen(backend: backend, pairBackend: FakePairBackend())));
      await _settle(tester);

      expect(find.byKey(const Key('arca-mode-rotate')), findsNothing);
    });

    testWidgets('cancelling drops the key in the bridge and wipes the phrase from the screen', (tester) async {
      final backend = await shown(tester);
      await openAndBegin(tester, backend);

      await tapRoute(tester, 'arca-rotation-cancel');

      expect(backend.cancelCalls, greaterThan(0));
      expect(find.text('1. word01'), findsNothing);
      expect(backend.confirmed, isEmpty);
    });

    testWidgets('leaving the screen with the phrase showing drops the key in the bridge', (tester) async {
      final backend = await shown(tester);
      await openAndBegin(tester, backend);

      await _back(tester);
      await settleRoute(tester);

      expect(backend.cancelCalls, greaterThan(0));
      expect(find.text('1. word01'), findsNothing);
    });

    testWidgets('a double tap on the final "yes" confirms once', (tester) async {
      final backend = await shown(tester);
      await openAndBegin(tester, backend);
      await fillAndDeclare(tester, backend);
      await tapRoute(tester, 'arca-rotation-confirm');

      final onPressed = tester.widget<FilledButton>(find.byKey(const Key('arca-rotation-confirm-yes'))).onPressed!;
      onPressed();
      onPressed();
      await settleRoute(tester);

      expect(backend.confirmed.length, 1);
      // A second pop would take the rotation screen away without its `true`: the sync that sends the new epoch would never run.
      expect(backend.syncCalls.length, 1);
    });

    testWidgets('the screen speaks Portuguese when the app does', (tester) async {
      final backend = await shown(tester, locale: const Locale('pt'));
      backend.beginFailure = _rotationFailure(bridge_rot.ArcaRotationErrorKind.notInArcaMode);
      await tapRoute(tester, 'arca-mode-rotate');
      await tapRoute(tester, 'arca-rotation-begin');

      expect(find.text(arcaRotationErrorText(pt, bridge_rot.ArcaRotationErrorKind.notInArcaMode)), findsOneWidget);
    });
  });
}

/// A stand-in for the bridge of the swap screens the Arca mode screen opens: records what they start, and never answers.
class FakePairBackend implements ArcaPairBackend {
  final startedSwapGrant = <Map<String, String>>[];
  final startedSwapReplace = <Map<String, String>>[];

  @override
  Future<bridge_pair.ArcaPairRole> role() async => bridge_pair.ArcaPairRole.grant;

  @override
  Future<void> start({required String hubUrl, required String deviceToken, required String deviceId}) async {}

  @override
  Future<void> startGrant({required String hubUrl, required String deviceToken}) async {}

  @override
  Future<void> startSwapGrant({required String hubUrl, required String deviceToken}) async {
    startedSwapGrant.add({'hubUrl': hubUrl, 'deviceToken': deviceToken});
  }

  @override
  Future<void> startSwapReplace({required String hubUrl, required String deviceToken, required String deviceId}) async {
    startedSwapReplace.add({'hubUrl': hubUrl, 'deviceToken': deviceToken, 'deviceId': deviceId});
  }

  @override
  Future<void> pick(int index) async {}

  @override
  Future<bridge_pair.ArcaPairStep> next() => Completer<bridge_pair.ArcaPairStep>().future;

  @override
  Future<void> answer(String typed) async {}

  @override
  Future<void> cancel() async {}
}
