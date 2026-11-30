import '../l10n/generated/app_localizations.dart';
import '../src/rust/api/arca_mode.dart' as bridge;
import '../src/rust/api/arca_rotation.dart' as bridge_rotation;
import 'vault_paths.dart';

/// What the arca mode screen needs from the Rust bridge, so a test can stand in for it (tests never load `RustLib`).
abstract class ArcaModeBackend {
  Future<bridge.ArcaModeStatusDto> status();

  /// Turns the mode on. Throws `bridge.ArcaModeFailure`.
  Future<void> enable();

  /// One cycle. `allowInsecureHttp` only after the person was warned: with it the bridge accepts plain http to any host.
  Future<bridge.ArcaSyncDto> syncRun({required String hubUrl, required String deviceToken, required bool allowInsecureHttp});

  Future<List<bridge.PendingEpochDto>> epochsPending();

  /// How many of [seen] were acknowledged. 0 means the list changed under the person.
  Future<int> epochsAcknowledge(List<bridge.PendingEpochDto> seen);

  /// Starts a key rotation: the 24 words of the new key (shown once) and which of them to type back. Writes nothing. Throws
  /// `bridge_rotation.ArcaRotationFailure`.
  Future<bridge_rotation.RotationStartDto> rotationBegin();

  /// Resumes a rotation that stopped half way, from its 24 words (they are the confirmation: no words are asked back).
  Future<void> rotationResume(String phrase);

  /// Rotates to the key waiting in the bridge. `revokedOnHub` is the person's statement about the lost device's token.
  Future<void> rotationConfirm({required List<String> typedWords, required bool revokedOnHub});

  /// Drops the key that was waiting. Nothing was written.
  Future<void> rotationCancel();
}

/// The sentence for a rotation failure kind, in the app's language (the Rust text is English and never shown as the main message).
///
/// A refusal (`sameKey`, `busy`, `syncFirst`, `storageChanged`, `needsRepair`, `newerEpoch`) is a sentence about THIS attempt plus the
/// cause and what resolves it. Only the key in use is cured by a new key; the rest say what to do instead. [resuming] is true when the
/// person typed the 24 words of a key (a resume): an earlier attempt may already have published that very key, so the sentence must
/// not say it was discarded, and says to keep the words. Otherwise the key was just made and is spent.
String arcaRotationErrorText(AppLocalizations l10n, bridge_rotation.ArcaRotationErrorKind kind, {bool resuming = false}) {
  String refusal(String cause) => '${resuming ? l10n.arcaRotationNotWrittenResume : l10n.arcaRotationNotWrittenNew} $cause';
  return switch (kind) {
    bridge_rotation.ArcaRotationErrorKind.notInArcaMode => l10n.arcaRotationErrNotInArcaMode,
    bridge_rotation.ArcaRotationErrorKind.notDeclared => l10n.arcaRotationErrNotDeclared,
    bridge_rotation.ArcaRotationErrorKind.wordMismatch => l10n.arcaRotationErrWordMismatch,
    bridge_rotation.ArcaRotationErrorKind.badPhrase => l10n.arcaRotationErrBadPhrase,
    bridge_rotation.ArcaRotationErrorKind.noRotation => l10n.arcaRotationErrNoRotation,
    bridge_rotation.ArcaRotationErrorKind.sameKey => refusal(resuming ? l10n.arcaRotationCauseSameKeyResume : l10n.arcaRotationCauseSameKey),
    bridge_rotation.ArcaRotationErrorKind.busy => refusal(l10n.arcaRotationCauseBusy),
    bridge_rotation.ArcaRotationErrorKind.syncFirst => refusal(l10n.arcaRotationCauseSyncFirst),
    bridge_rotation.ArcaRotationErrorKind.storageChanged => refusal(l10n.arcaRotationCauseStorageChanged),
    bridge_rotation.ArcaRotationErrorKind.needsRepair => refusal(l10n.arcaRotationCauseNeedsRepair),
    // Nothing of a new key is stored here (warden ADR 0004). Typed words complete nothing; a key just made was never published.
    bridge_rotation.ArcaRotationErrorKind.nothingToResume => resuming ? l10n.arcaRotationErrNothingPublished : l10n.arcaRotationErrNothingToResume,
    // On a resume a newer epoch suggests the phrase may NOT be the one an earlier attempt published (that one would have been adopted),
    // so the sentence about an earlier attempt would not hold: its own text, with no context prefix. It is not proof: a forged object of
    // a greater epoch (its header is not authenticated) gives the same error with the right phrase, and the text says so.
    bridge_rotation.ArcaRotationErrorKind.newerEpoch => resuming ? l10n.arcaRotationErrNewerEpochResume : refusal(l10n.arcaRotationCauseNewerEpoch),
    bridge_rotation.ArcaRotationErrorKind.failed => l10n.arcaRotationErrFailed,
    bridge_rotation.ArcaRotationErrorKind.classEmptied => l10n.arcaRotationErrClassEmptied,
    bridge_rotation.ArcaRotationErrorKind.other => l10n.arcaRotationErrOther,
  };
}

/// The sentence for a failure kind, in the app's language (the Rust text is English and never shown as the main message).
String arcaModeErrorText(AppLocalizations l10n, bridge.ArcaModeErrorKind kind) => switch (kind) {
      bridge.ArcaModeErrorKind.notInArcaMode => l10n.arcaModeErrNotInArcaMode,
      bridge.ArcaModeErrorKind.alreadyOn => l10n.arcaModeErrAlreadyOn,
      bridge.ArcaModeErrorKind.noKey => l10n.arcaModeErrNoKey,
      bridge.ArcaModeErrorKind.sendPending => l10n.arcaModeErrSendPending,
      bridge.ArcaModeErrorKind.insecureUrl => l10n.arcaModeErrInsecureUrl,
      bridge.ArcaModeErrorKind.badUrl => l10n.arcaModeErrBadUrl,
      bridge.ArcaModeErrorKind.badToken => l10n.arcaModeErrBadToken,
      bridge.ArcaModeErrorKind.unauthorized => l10n.arcaModeErrUnauthorized,
      bridge.ArcaModeErrorKind.other => l10n.arcaModeErrOther,
    };

/// The first hex digits of a manifest id (`manifest/<hex>`), enough for a person to tell two apart (never used to look anything up).
String epochShortId(String id) {
  final hex = id.substring(id.indexOf('/') + 1);
  return hex.length <= 12 ? hex : hex.substring(0, 12);
}

/// The real backend: the Rust bridge, over the same four sync paths the Sync screen uses.
class BridgeArcaModeBackend implements ArcaModeBackend {
  @override
  Future<bridge.ArcaModeStatusDto> status() async {
    final paths = await VaultPaths.resolve();
    return bridge.arcaModeStatus(vaultRoot: paths.vaultRoot, configPath: paths.configPath, secretsPath: paths.secretsPath, manifestPath: paths.manifestPath);
  }

  @override
  Future<void> enable() async {
    final paths = await VaultPaths.resolve();
    await bridge.arcaModeEnable(
      vaultRoot: paths.vaultRoot,
      configPath: paths.configPath,
      secretsPath: paths.secretsPath,
      manifestPath: paths.manifestPath,
      nowMs: BigInt.from(DateTime.now().millisecondsSinceEpoch),
    );
  }

  @override
  Future<bridge.ArcaSyncDto> syncRun({required String hubUrl, required String deviceToken, required bool allowInsecureHttp}) async {
    final paths = await VaultPaths.resolve();
    return bridge.arcaSyncRun(
      vaultRoot: paths.vaultRoot,
      configPath: paths.configPath,
      secretsPath: paths.secretsPath,
      manifestPath: paths.manifestPath,
      hubUrl: hubUrl,
      deviceToken: deviceToken,
      allowInsecureHttp: allowInsecureHttp,
      nowMs: BigInt.from(DateTime.now().millisecondsSinceEpoch),
    );
  }

  @override
  Future<List<bridge.PendingEpochDto>> epochsPending() async {
    final paths = await VaultPaths.resolve();
    return bridge.arcaEpochsPending(vaultRoot: paths.vaultRoot, configPath: paths.configPath, secretsPath: paths.secretsPath, manifestPath: paths.manifestPath);
  }

  @override
  Future<int> epochsAcknowledge(List<bridge.PendingEpochDto> seen) async {
    final paths = await VaultPaths.resolve();
    return bridge.arcaEpochsAcknowledge(vaultRoot: paths.vaultRoot, configPath: paths.configPath, secretsPath: paths.secretsPath, manifestPath: paths.manifestPath, seen: seen);
  }

  @override
  Future<bridge_rotation.RotationStartDto> rotationBegin() async {
    final paths = await VaultPaths.resolve();
    return bridge_rotation.arcaRotationBegin(vaultRoot: paths.vaultRoot, configPath: paths.configPath, secretsPath: paths.secretsPath, manifestPath: paths.manifestPath);
  }

  @override
  Future<void> rotationResume(String phrase) async {
    final paths = await VaultPaths.resolve();
    await bridge_rotation.arcaRotationResume(vaultRoot: paths.vaultRoot, configPath: paths.configPath, secretsPath: paths.secretsPath, manifestPath: paths.manifestPath, phrase: phrase);
  }

  @override
  Future<void> rotationConfirm({required List<String> typedWords, required bool revokedOnHub}) async {
    final paths = await VaultPaths.resolve();
    await bridge_rotation.arcaRotationConfirm(
      vaultRoot: paths.vaultRoot,
      configPath: paths.configPath,
      secretsPath: paths.secretsPath,
      manifestPath: paths.manifestPath,
      typedWords: typedWords,
      revokedOnHub: revokedOnHub,
      nowMs: BigInt.from(DateTime.now().millisecondsSinceEpoch),
    );
  }

  @override
  Future<void> rotationCancel() => bridge_rotation.arcaRotationCancel();
}
