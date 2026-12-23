import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mobile/l10n/generated/app_localizations_en.dart';
import 'package:mobile/screens/pairing_host.dart';

import '../helpers/test_app.dart';

void main() {
  final l10n = AppLocalizationsEn();
  final show = find.widgetWithText(OutlinedButton, l10n.syncShowCode);

  late List<Completer<String>> begins;
  late List<Completer<void>> waits;
  late List<String?> errors;
  late int paired;
  late PairingHostController controller;

  setUp(() {
    begins = [];
    waits = [];
    errors = [];
    paired = 0;
    controller = PairingHostController(
      begin: () => (begins..add(Completer<String>())).last.future,
      wait: () => (waits..add(Completer<void>())).last.future,
      onError: errors.add,
      onPaired: () async => paired++,
    );
  });

  tearDown(() => controller.dispose());

  Future<void> open(WidgetTester tester) => tester.pumpWidget(
        testApp(home: Scaffold(body: PairingHostView(controller: controller, completed: const Text('done')))),
      );

  testWidgets('a failed pairing hides the exposed code and offers a new one', (tester) async {
    await open(tester);
    await tester.tap(show);
    begins.single.complete('ABCD23456789');
    await tester.pump();
    expect(find.text('ABCD23456789'), findsOneWidget);

    waits.single.completeError('exposed');
    await tester.pumpAndSettle();
    expect(errors.last, 'exposed');
    expect(find.text('ABCD23456789'), findsNothing, reason: 'the exposed code is still on screen');
    expect(show, findsOneWidget, reason: 'no way to ask for a new code');

    await tester.tap(show);
    await tester.pump();
    expect(errors.last, isNull);
    expect(find.text('ABCD23456789'), findsNothing, reason: 'the old code came back while the new one was on its way');
    begins.last.complete('EFGH23456789');
    await tester.pump();
    expect(find.text('EFGH23456789'), findsOneWidget);
    expect(find.text(l10n.syncWaitingDevice), findsOneWidget);

    waits.last.complete();
    // One pump may only run the continuation, leaving the rebuild it asks for to a later frame.
    await tester.pumpAndSettle();
    expect(find.text('done'), findsOneWidget);
    expect(paired, 1);
  });
}
