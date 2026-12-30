import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:intl/intl.dart' as intl;

import 'app_localizations_en.dart';
import 'app_localizations_pt.dart';

// ignore_for_file: type=lint

/// Callers can lookup localized strings with an instance of AppLocalizations
/// returned by `AppLocalizations.of(context)`.
///
/// Applications need to include `AppLocalizations.delegate()` in their app's
/// `localizationDelegates` list, and the locales they support in the app's
/// `supportedLocales` list. For example:
///
/// ```dart
/// import 'generated/app_localizations.dart';
///
/// return MaterialApp(
///   localizationsDelegates: AppLocalizations.localizationsDelegates,
///   supportedLocales: AppLocalizations.supportedLocales,
///   home: MyApplicationHome(),
/// );
/// ```
///
/// ## Update pubspec.yaml
///
/// Please make sure to update your pubspec.yaml to include the following
/// packages:
///
/// ```yaml
/// dependencies:
///   # Internationalization support.
///   flutter_localizations:
///     sdk: flutter
///   intl: any # Use the pinned version from flutter_localizations
///
///   # Rest of dependencies
/// ```
///
/// ## iOS Applications
///
/// iOS applications define key application metadata, including supported
/// locales, in an Info.plist file that is built into the application bundle.
/// To configure the locales supported by your app, you’ll need to edit this
/// file.
///
/// First, open your project’s ios/Runner.xcworkspace Xcode workspace file.
/// Then, in the Project Navigator, open the Info.plist file under the Runner
/// project’s Runner folder.
///
/// Next, select the Information Property List item, select Add Item from the
/// Editor menu, then select Localizations from the pop-up menu.
///
/// Select and expand the newly-created Localizations item then, for each
/// locale your application supports, add a new item and select the locale
/// you wish to add from the pop-up menu in the Value field. This list should
/// be consistent with the languages listed in the AppLocalizations.supportedLocales
/// property.
abstract class AppLocalizations {
  AppLocalizations(String locale)
    : localeName = intl.Intl.canonicalizedLocale(locale.toString());

  final String localeName;

  static AppLocalizations of(BuildContext context) {
    return Localizations.of<AppLocalizations>(context, AppLocalizations)!;
  }

  static const LocalizationsDelegate<AppLocalizations> delegate =
      _AppLocalizationsDelegate();

  /// A list of this localizations delegate along with the default localizations
  /// delegates.
  ///
  /// Returns a list of localizations delegates containing this delegate along with
  /// GlobalMaterialLocalizations.delegate, GlobalCupertinoLocalizations.delegate,
  /// and GlobalWidgetsLocalizations.delegate.
  ///
  /// Additional delegates can be added by appending to this list in
  /// MaterialApp. This list does not have to be used at all if a custom list
  /// of delegates is preferred or required.
  static const List<LocalizationsDelegate<dynamic>> localizationsDelegates =
      <LocalizationsDelegate<dynamic>>[
        delegate,
        GlobalMaterialLocalizations.delegate,
        GlobalCupertinoLocalizations.delegate,
        GlobalWidgetsLocalizations.delegate,
      ];

  /// A list of this localizations delegate's supported locales.
  static const List<Locale> supportedLocales = <Locale>[
    Locale('en'),
    Locale('pt'),
  ];

  /// No description provided for @languageLabel.
  ///
  /// In en, this message translates to:
  /// **'Language'**
  String get languageLabel;

  /// No description provided for @languageEnglish.
  ///
  /// In en, this message translates to:
  /// **'English'**
  String get languageEnglish;

  /// No description provided for @languagePortuguese.
  ///
  /// In en, this message translates to:
  /// **'Português (Brasil)'**
  String get languagePortuguese;

  /// No description provided for @languageSystem.
  ///
  /// In en, this message translates to:
  /// **'Follow the system'**
  String get languageSystem;

  /// No description provided for @themeToLight.
  ///
  /// In en, this message translates to:
  /// **'Switch to the light theme'**
  String get themeToLight;

  /// No description provided for @themeToDark.
  ///
  /// In en, this message translates to:
  /// **'Switch to the dark theme'**
  String get themeToDark;

  /// No description provided for @commonCancel.
  ///
  /// In en, this message translates to:
  /// **'Cancel'**
  String get commonCancel;

  /// No description provided for @commonSave.
  ///
  /// In en, this message translates to:
  /// **'Save'**
  String get commonSave;

  /// No description provided for @commonEdit.
  ///
  /// In en, this message translates to:
  /// **'Edit'**
  String get commonEdit;

  /// No description provided for @commonRemove.
  ///
  /// In en, this message translates to:
  /// **'Remove'**
  String get commonRemove;

  /// No description provided for @commonDelete.
  ///
  /// In en, this message translates to:
  /// **'Delete'**
  String get commonDelete;

  /// No description provided for @commonKeep.
  ///
  /// In en, this message translates to:
  /// **'Keep'**
  String get commonKeep;

  /// No description provided for @commonClose.
  ///
  /// In en, this message translates to:
  /// **'Close'**
  String get commonClose;

  /// No description provided for @commonRefresh.
  ///
  /// In en, this message translates to:
  /// **'Refresh'**
  String get commonRefresh;

  /// No description provided for @commonLoading.
  ///
  /// In en, this message translates to:
  /// **'Loading…'**
  String get commonLoading;

  /// No description provided for @commonCopy.
  ///
  /// In en, this message translates to:
  /// **'Copy'**
  String get commonCopy;

  /// No description provided for @commonDone.
  ///
  /// In en, this message translates to:
  /// **'Done'**
  String get commonDone;

  /// No description provided for @commonTryAgain.
  ///
  /// In en, this message translates to:
  /// **'Try again'**
  String get commonTryAgain;

  /// No description provided for @folderTitle.
  ///
  /// In en, this message translates to:
  /// **'Working folder'**
  String get folderTitle;

  /// No description provided for @folderHint.
  ///
  /// In en, this message translates to:
  /// **'The AI reads and writes in this folder, and the shell starts there (each command asks for your yes). It applies to the whole conversation and does not change afterwards.'**
  String get folderHint;

  /// No description provided for @folderThisHub.
  ///
  /// In en, this message translates to:
  /// **'This hub'**
  String get folderThisHub;

  /// No description provided for @folderYours.
  ///
  /// In en, this message translates to:
  /// **'Your folders'**
  String get folderYours;

  /// No description provided for @folderUp.
  ///
  /// In en, this message translates to:
  /// **'Up'**
  String get folderUp;

  /// No description provided for @folderEmpty.
  ///
  /// In en, this message translates to:
  /// **'No subfolders.'**
  String get folderEmpty;

  /// No description provided for @folderUse.
  ///
  /// In en, this message translates to:
  /// **'Use this folder'**
  String get folderUse;

  /// No description provided for @connTitle.
  ///
  /// In en, this message translates to:
  /// **'Warden — Server Connection'**
  String get connTitle;

  /// No description provided for @connDiscoverTooltip.
  ///
  /// In en, this message translates to:
  /// **'Discover hubs on the local network'**
  String get connDiscoverTooltip;

  /// No description provided for @connScanTooltip.
  ///
  /// In en, this message translates to:
  /// **'Scan QR to fill in connection'**
  String get connScanTooltip;

  /// No description provided for @connAccountTooltip.
  ///
  /// In en, this message translates to:
  /// **'My account'**
  String get connAccountTooltip;

  /// No description provided for @connSyncTooltip.
  ///
  /// In en, this message translates to:
  /// **'Sync'**
  String get connSyncTooltip;

  /// No description provided for @connSkillsTooltip.
  ///
  /// In en, this message translates to:
  /// **'Skills'**
  String get connSkillsTooltip;

  /// No description provided for @connHost.
  ///
  /// In en, this message translates to:
  /// **'Server host'**
  String get connHost;

  /// No description provided for @connPort.
  ///
  /// In en, this message translates to:
  /// **'Port'**
  String get connPort;

  /// No description provided for @connUseTls.
  ///
  /// In en, this message translates to:
  /// **'Use TLS (wss://)'**
  String get connUseTls;

  /// No description provided for @connUseTlsHint.
  ///
  /// In en, this message translates to:
  /// **'For a hub serving HTTPS — use the name its certificate covers, e.g. hub.tailXXXX.ts.net'**
  String get connUseTlsHint;

  /// No description provided for @connPairingKey.
  ///
  /// In en, this message translates to:
  /// **'Pairing key'**
  String get connPairingKey;

  /// No description provided for @connUsername.
  ///
  /// In en, this message translates to:
  /// **'Username'**
  String get connUsername;

  /// No description provided for @connPassword.
  ///
  /// In en, this message translates to:
  /// **'Password'**
  String get connPassword;

  /// No description provided for @connPasswordHint.
  ///
  /// In en, this message translates to:
  /// **'Only needed the first time on this phone'**
  String get connPasswordHint;

  /// No description provided for @connAuthKey.
  ///
  /// In en, this message translates to:
  /// **'Auth key'**
  String get connAuthKey;

  /// No description provided for @connAuthKeyHint.
  ///
  /// In en, this message translates to:
  /// **'Pairing key, or an invite code'**
  String get connAuthKeyHint;

  /// No description provided for @connDeviceName.
  ///
  /// In en, this message translates to:
  /// **'Device name'**
  String get connDeviceName;

  /// No description provided for @connResume.
  ///
  /// In en, this message translates to:
  /// **'Resume chat'**
  String get connResume;

  /// No description provided for @connDisconnect.
  ///
  /// In en, this message translates to:
  /// **'Disconnect'**
  String get connDisconnect;

  /// No description provided for @connConnect.
  ///
  /// In en, this message translates to:
  /// **'Connect'**
  String get connConnect;

  /// No description provided for @connFillAccount.
  ///
  /// In en, this message translates to:
  /// **'Fill in host, port, username, password and device name'**
  String get connFillAccount;

  /// No description provided for @connFillKey.
  ///
  /// In en, this message translates to:
  /// **'Fill in host, port, auth key and device name'**
  String get connFillKey;

  /// No description provided for @connLocked.
  ///
  /// In en, this message translates to:
  /// **'Your data is locked because the hub restarted. Sign in with your username and password once to unlock it.'**
  String get connLocked;

  /// No description provided for @connChoosePassword.
  ///
  /// In en, this message translates to:
  /// **'Choose your own password to continue'**
  String get connChoosePassword;

  /// No description provided for @connDiscoveryFailed.
  ///
  /// In en, this message translates to:
  /// **'Discovery failed: {error}'**
  String connDiscoveryFailed(String error);

  /// No description provided for @connNoHub.
  ///
  /// In en, this message translates to:
  /// **'No hub answered on the local network.'**
  String get connNoHub;

  /// No description provided for @connHubsFound.
  ///
  /// In en, this message translates to:
  /// **'Hubs found'**
  String get connHubsFound;

  /// No description provided for @connStatusDisconnected.
  ///
  /// In en, this message translates to:
  /// **'Disconnected'**
  String get connStatusDisconnected;

  /// No description provided for @connStatusDisconnectedWhy.
  ///
  /// In en, this message translates to:
  /// **'Disconnected: {reason}'**
  String connStatusDisconnectedWhy(String reason);

  /// No description provided for @connStatusConnecting.
  ///
  /// In en, this message translates to:
  /// **'Connecting…'**
  String get connStatusConnecting;

  /// No description provided for @connStatusConnected.
  ///
  /// In en, this message translates to:
  /// **'Connected to {server}'**
  String connStatusConnected(String server);

  /// No description provided for @connStatusError.
  ///
  /// In en, this message translates to:
  /// **'Error: {message}'**
  String connStatusError(String message);

  /// No description provided for @qrTitle.
  ///
  /// In en, this message translates to:
  /// **'Scan the hub\'s QR'**
  String get qrTitle;

  /// No description provided for @qrNotRecognized.
  ///
  /// In en, this message translates to:
  /// **'QR code not recognized — scan the QR of the desktop\'s Workspace.'**
  String get qrNotRecognized;

  /// No description provided for @categoryDeleteData.
  ///
  /// In en, this message translates to:
  /// **'Delete data'**
  String get categoryDeleteData;

  /// No description provided for @categorySpendMoney.
  ///
  /// In en, this message translates to:
  /// **'Spend money'**
  String get categorySpendMoney;

  /// No description provided for @categoryCriticalInfra.
  ///
  /// In en, this message translates to:
  /// **'Touch critical infrastructure (shell, SSH, nodes)'**
  String get categoryCriticalInfra;

  /// No description provided for @categoryExternalMessage.
  ///
  /// In en, this message translates to:
  /// **'Send an external message (browser, outside services)'**
  String get categoryExternalMessage;

  /// No description provided for @categoryPublishCode.
  ///
  /// In en, this message translates to:
  /// **'Publish code'**
  String get categoryPublishCode;

  /// No description provided for @categoryImportantConfig.
  ///
  /// In en, this message translates to:
  /// **'Change important configuration (scheduled tasks)'**
  String get categoryImportantConfig;

  /// No description provided for @categoryElevatedAgent.
  ///
  /// In en, this message translates to:
  /// **'Create or change agents'**
  String get categoryElevatedAgent;

  /// No description provided for @autonomy1.
  ///
  /// In en, this message translates to:
  /// **'1 — only answers, no tools'**
  String get autonomy1;

  /// No description provided for @autonomy2.
  ///
  /// In en, this message translates to:
  /// **'2 — suggests: reads, refuses the rest with a suggestion'**
  String get autonomy2;

  /// No description provided for @autonomy3.
  ///
  /// In en, this message translates to:
  /// **'3 — asks for your yes before any change'**
  String get autonomy3;

  /// No description provided for @autonomy4.
  ///
  /// In en, this message translates to:
  /// **'4 — acts on its own (the checked kinds still ask)'**
  String get autonomy4;

  /// No description provided for @autonomy5.
  ///
  /// In en, this message translates to:
  /// **'5 — also manages its reports on its own'**
  String get autonomy5;

  /// No description provided for @sideTo.
  ///
  /// In en, this message translates to:
  /// **'to {name}'**
  String sideTo(String name);

  /// No description provided for @sideFrom.
  ///
  /// In en, this message translates to:
  /// **'from {name}'**
  String sideFrom(String name);

  /// No description provided for @sideScheduledTask.
  ///
  /// In en, this message translates to:
  /// **'scheduled task'**
  String get sideScheduledTask;

  /// No description provided for @sideWebhook.
  ///
  /// In en, this message translates to:
  /// **'webhook'**
  String get sideWebhook;

  /// No description provided for @sideButton.
  ///
  /// In en, this message translates to:
  /// **'Notes and runs'**
  String get sideButton;

  /// No description provided for @sideButtonCount.
  ///
  /// In en, this message translates to:
  /// **'Notes and runs ({count})'**
  String sideButtonCount(int count);

  /// No description provided for @commonWait.
  ///
  /// In en, this message translates to:
  /// **'Wait…'**
  String get commonWait;

  /// No description provided for @commonConfirm.
  ///
  /// In en, this message translates to:
  /// **'Confirm'**
  String get commonConfirm;

  /// No description provided for @agentsTitle.
  ///
  /// In en, this message translates to:
  /// **'Agents'**
  String get agentsTitle;

  /// No description provided for @agentsTabOrganization.
  ///
  /// In en, this message translates to:
  /// **'Organization'**
  String get agentsTabOrganization;

  /// No description provided for @agentsTabTasks.
  ///
  /// In en, this message translates to:
  /// **'Tasks'**
  String get agentsTabTasks;

  /// No description provided for @agentsTabActivity.
  ///
  /// In en, this message translates to:
  /// **'Activity'**
  String get agentsTabActivity;

  /// No description provided for @pairingWrong.
  ///
  /// In en, this message translates to:
  /// **'Wrong pairing key.'**
  String get pairingWrong;

  /// No description provided for @pairingLabel.
  ///
  /// In en, this message translates to:
  /// **'Hub\'s pairing key'**
  String get pairingLabel;

  /// No description provided for @pairingHelper.
  ///
  /// In en, this message translates to:
  /// **'Asked on every change; never kept.'**
  String get pairingHelper;

  /// No description provided for @positionTitle.
  ///
  /// In en, this message translates to:
  /// **'Position of {agent}'**
  String positionTitle(String agent);

  /// No description provided for @positionRole.
  ///
  /// In en, this message translates to:
  /// **'Role'**
  String get positionRole;

  /// No description provided for @positionRoleHint.
  ///
  /// In en, this message translates to:
  /// **'e.g. backend lead'**
  String get positionRoleHint;

  /// No description provided for @positionReportsTo.
  ///
  /// In en, this message translates to:
  /// **'Reports to'**
  String get positionReportsTo;

  /// No description provided for @positionReportsHelper.
  ///
  /// In en, this message translates to:
  /// **'Whoever reports to {agent} goes with it.'**
  String positionReportsHelper(String agent);

  /// No description provided for @positionNobody.
  ///
  /// In en, this message translates to:
  /// **'Nobody (top of the tree)'**
  String get positionNobody;

  /// No description provided for @powersTitle.
  ///
  /// In en, this message translates to:
  /// **'Powers of {agent}'**
  String powersTitle(String agent);

  /// No description provided for @powersAutonomy.
  ///
  /// In en, this message translates to:
  /// **'Autonomy'**
  String get powersAutonomy;

  /// No description provided for @powersLevel5.
  ///
  /// In en, this message translates to:
  /// **'Level 5 only counts for an agent that may manage agents, and {agent} may not: that is turned on in the settings.'**
  String powersLevel5(String agent);

  /// No description provided for @powersStartTasks.
  ///
  /// In en, this message translates to:
  /// **'Can start background work'**
  String get powersStartTasks;

  /// No description provided for @powersCreateWorkers.
  ///
  /// In en, this message translates to:
  /// **'Can create temporary agents'**
  String get powersCreateWorkers;

  /// No description provided for @powersMessageUser.
  ///
  /// In en, this message translates to:
  /// **'Can start a conversation with you'**
  String get powersMessageUser;

  /// No description provided for @powersChooseModels.
  ///
  /// In en, this message translates to:
  /// **'Can pick the model of the tasks it delegates'**
  String get powersChooseModels;

  /// No description provided for @powersAsks.
  ///
  /// In en, this message translates to:
  /// **'Asks for your yes before (even when acting on its own):'**
  String get powersAsks;

  /// No description provided for @limitTitle.
  ///
  /// In en, this message translates to:
  /// **'Models of {agent}'**
  String limitTitle(String agent);

  /// No description provided for @limitHint.
  ///
  /// In en, this message translates to:
  /// **'The models it can pick for the tasks it delegates. None checked leaves the choice open; with one, it dictates the model.'**
  String get limitHint;

  /// No description provided for @limitNone.
  ///
  /// In en, this message translates to:
  /// **'The hub has no providers or policies to pick from.'**
  String get limitNone;

  /// No description provided for @limitPolicy.
  ///
  /// In en, this message translates to:
  /// **'{id} (policy)'**
  String limitPolicy(String id);

  /// No description provided for @limitDefault.
  ///
  /// In en, this message translates to:
  /// **'Default'**
  String get limitDefault;

  /// No description provided for @limitDefaultHelper.
  ///
  /// In en, this message translates to:
  /// **'What a task gets when {agent} does not pick.'**
  String limitDefaultHelper(String agent);

  /// No description provided for @policyNew.
  ///
  /// In en, this message translates to:
  /// **'New policy'**
  String get policyNew;

  /// No description provided for @policyTitle.
  ///
  /// In en, this message translates to:
  /// **'Policy {id}'**
  String policyTitle(String id);

  /// No description provided for @policyName.
  ///
  /// In en, this message translates to:
  /// **'Name'**
  String get policyName;

  /// No description provided for @policyAnsweredBy.
  ///
  /// In en, this message translates to:
  /// **'Answered by'**
  String get policyAnsweredBy;

  /// No description provided for @policyWhen.
  ///
  /// In en, this message translates to:
  /// **'When to pick it (one line)'**
  String get policyWhen;

  /// No description provided for @policyWhenHint.
  ///
  /// In en, this message translates to:
  /// **'e.g. simple, cheap work'**
  String get policyWhenHint;

  /// No description provided for @policySave.
  ///
  /// In en, this message translates to:
  /// **'Save policy'**
  String get policySave;

  /// No description provided for @newAgentTop.
  ///
  /// In en, this message translates to:
  /// **'New agent at the top'**
  String get newAgentTop;

  /// No description provided for @newAgentUnder.
  ///
  /// In en, this message translates to:
  /// **'New agent under {parent}'**
  String newAgentUnder(String parent);

  /// No description provided for @newAgentName.
  ///
  /// In en, this message translates to:
  /// **'Name'**
  String get newAgentName;

  /// No description provided for @newAgentNameHint.
  ///
  /// In en, this message translates to:
  /// **'e.g. reviewer'**
  String get newAgentNameHint;

  /// No description provided for @newAgentRole.
  ///
  /// In en, this message translates to:
  /// **'Role (optional)'**
  String get newAgentRole;

  /// No description provided for @newAgentDoes.
  ///
  /// In en, this message translates to:
  /// **'What it does'**
  String get newAgentDoes;

  /// No description provided for @newAgentHelper.
  ///
  /// In en, this message translates to:
  /// **'Starts careful: read-only tools, asks before any change, and cannot delegate or manage agents until a person turns that on.'**
  String get newAgentHelper;

  /// No description provided for @newAgentAdd.
  ///
  /// In en, this message translates to:
  /// **'Add agent'**
  String get newAgentAdd;

  /// No description provided for @orgRestarts.
  ///
  /// In en, this message translates to:
  /// **'The hub restarts with the change.'**
  String get orgRestarts;

  /// No description provided for @orgChange.
  ///
  /// In en, this message translates to:
  /// **'Change {agent}'**
  String orgChange(String agent);

  /// No description provided for @orgAdd.
  ///
  /// In en, this message translates to:
  /// **'Add {agent}'**
  String orgAdd(String agent);

  /// No description provided for @orgSavePolicy.
  ///
  /// In en, this message translates to:
  /// **'Save the policy {id}'**
  String orgSavePolicy(String id);

  /// No description provided for @orgRemovePolicy.
  ///
  /// In en, this message translates to:
  /// **'Remove the policy {id}'**
  String orgRemovePolicy(String id);

  /// No description provided for @delegationOpen.
  ///
  /// In en, this message translates to:
  /// **'Open: the agent picks any model for each task it delegates.'**
  String get delegationOpen;

  /// No description provided for @delegationDictated.
  ///
  /// In en, this message translates to:
  /// **'Dictated: every task it delegates runs on {model}.'**
  String delegationDictated(String model);

  /// No description provided for @delegationLimited.
  ///
  /// In en, this message translates to:
  /// **'Limited to {count} models; {model} is what a task gets when the agent does not pick.'**
  String delegationLimited(int count, String model);

  /// No description provided for @taskPending.
  ///
  /// In en, this message translates to:
  /// **'Pending'**
  String get taskPending;

  /// No description provided for @taskRunning.
  ///
  /// In en, this message translates to:
  /// **'Running'**
  String get taskRunning;

  /// No description provided for @taskWaiting.
  ///
  /// In en, this message translates to:
  /// **'Waiting for an agent'**
  String get taskWaiting;

  /// No description provided for @taskPaused.
  ///
  /// In en, this message translates to:
  /// **'Paused'**
  String get taskPaused;

  /// No description provided for @taskDone.
  ///
  /// In en, this message translates to:
  /// **'Done'**
  String get taskDone;

  /// No description provided for @taskFailed.
  ///
  /// In en, this message translates to:
  /// **'Failed'**
  String get taskFailed;

  /// No description provided for @taskCancelled.
  ///
  /// In en, this message translates to:
  /// **'Stopped'**
  String get taskCancelled;

  /// No description provided for @taskActionPause.
  ///
  /// In en, this message translates to:
  /// **'Pause'**
  String get taskActionPause;

  /// No description provided for @taskActionResume.
  ///
  /// In en, this message translates to:
  /// **'Resume'**
  String get taskActionResume;

  /// No description provided for @taskActionCancel.
  ///
  /// In en, this message translates to:
  /// **'Stop'**
  String get taskActionCancel;

  /// No description provided for @grantDeleteData.
  ///
  /// In en, this message translates to:
  /// **'Delete data'**
  String get grantDeleteData;

  /// No description provided for @grantSpendMoney.
  ///
  /// In en, this message translates to:
  /// **'Spend money'**
  String get grantSpendMoney;

  /// No description provided for @grantCriticalInfra.
  ///
  /// In en, this message translates to:
  /// **'Critical infrastructure'**
  String get grantCriticalInfra;

  /// No description provided for @grantExternalMessage.
  ///
  /// In en, this message translates to:
  /// **'External message'**
  String get grantExternalMessage;

  /// No description provided for @grantPublishCode.
  ///
  /// In en, this message translates to:
  /// **'Publish code'**
  String get grantPublishCode;

  /// No description provided for @grantImportantConfig.
  ///
  /// In en, this message translates to:
  /// **'Important configuration'**
  String get grantImportantConfig;

  /// No description provided for @grantElevatedAgent.
  ///
  /// In en, this message translates to:
  /// **'Agent with elevated permission'**
  String get grantElevatedAgent;

  /// No description provided for @spendWindow.
  ///
  /// In en, this message translates to:
  /// **'in the last {hours} h'**
  String spendWindow(int hours);

  /// No description provided for @spendUnpricedOne.
  ///
  /// In en, this message translates to:
  /// **'{count} unpriced call'**
  String spendUnpricedOne(int count);

  /// No description provided for @spendUnpricedMany.
  ///
  /// In en, this message translates to:
  /// **'{count} unpriced calls'**
  String spendUnpricedMany(int count);

  /// No description provided for @spendUnder.
  ///
  /// In en, this message translates to:
  /// **'under {amount}'**
  String spendUnder(String amount);

  /// No description provided for @spendWithUnpriced.
  ///
  /// In en, this message translates to:
  /// **'{money} {window} (and {unpriced})'**
  String spendWithUnpriced(String money, String window, String unpriced);

  /// No description provided for @agoNow.
  ///
  /// In en, this message translates to:
  /// **'just now'**
  String get agoNow;

  /// No description provided for @agoMinutes.
  ///
  /// In en, this message translates to:
  /// **'{count} min ago'**
  String agoMinutes(int count);

  /// No description provided for @agoHours.
  ///
  /// In en, this message translates to:
  /// **'{count} h ago'**
  String agoHours(int count);

  /// No description provided for @agoDays.
  ///
  /// In en, this message translates to:
  /// **'{count} d ago'**
  String agoDays(int count);

  /// No description provided for @tallyDone.
  ///
  /// In en, this message translates to:
  /// **'{count} done'**
  String tallyDone(int count);

  /// No description provided for @tallyFailed.
  ///
  /// In en, this message translates to:
  /// **'{count} failed'**
  String tallyFailed(int count);

  /// No description provided for @tallyStopped.
  ///
  /// In en, this message translates to:
  /// **'{count} stopped'**
  String tallyStopped(int count);

  /// No description provided for @tallyRunning.
  ///
  /// In en, this message translates to:
  /// **'{count} running'**
  String tallyRunning(int count);

  /// No description provided for @tallyWaiting.
  ///
  /// In en, this message translates to:
  /// **'{count} waiting for an agent'**
  String tallyWaiting(int count);

  /// No description provided for @tallyPaused.
  ///
  /// In en, this message translates to:
  /// **'{count} paused'**
  String tallyPaused(int count);

  /// No description provided for @tallyPending.
  ///
  /// In en, this message translates to:
  /// **'{count} pending'**
  String tallyPending(int count);

  /// No description provided for @tallyTokens.
  ///
  /// In en, this message translates to:
  /// **'{tokens} tokens'**
  String tallyTokens(String tokens);

  /// No description provided for @tallyDelegated.
  ///
  /// In en, this message translates to:
  /// **'delegated {count}'**
  String tallyDelegated(int count);

  /// No description provided for @tallyActiveAgo.
  ///
  /// In en, this message translates to:
  /// **'active {ago}'**
  String tallyActiveAgo(String ago);

  /// No description provided for @activityNoAgent.
  ///
  /// In en, this message translates to:
  /// **'The assistant'**
  String get activityNoAgent;

  /// No description provided for @activityCreatedAgent.
  ///
  /// In en, this message translates to:
  /// **'{actor} created the agent {target}'**
  String activityCreatedAgent(String actor, String target);

  /// No description provided for @activityRemovedAgent.
  ///
  /// In en, this message translates to:
  /// **'{actor} removed the agent {target}'**
  String activityRemovedAgent(String actor, String target);

  /// No description provided for @activityUpdatedAgent.
  ///
  /// In en, this message translates to:
  /// **'{actor} changed the agent {target}'**
  String activityUpdatedAgent(String actor, String target);

  /// No description provided for @activityScheduledRan.
  ///
  /// In en, this message translates to:
  /// **'{actor} ran the scheduled task {target}'**
  String activityScheduledRan(String actor, String target);

  /// No description provided for @activityScheduledFailed.
  ///
  /// In en, this message translates to:
  /// **'The scheduled task {target} failed'**
  String activityScheduledFailed(String target);

  /// No description provided for @activityWebhookRan.
  ///
  /// In en, this message translates to:
  /// **'{actor} answered the webhook {target}'**
  String activityWebhookRan(String actor, String target);

  /// No description provided for @activityWebhookFailed.
  ///
  /// In en, this message translates to:
  /// **'The webhook {target} failed'**
  String activityWebhookFailed(String target);

  /// No description provided for @activityDelegated.
  ///
  /// In en, this message translates to:
  /// **'{actor} delegated a task to {target}'**
  String activityDelegated(String actor, String target);

  /// No description provided for @activityStarted.
  ///
  /// In en, this message translates to:
  /// **'{actor} started the task'**
  String activityStarted(String actor);

  /// No description provided for @activityDone.
  ///
  /// In en, this message translates to:
  /// **'{actor} finished the task'**
  String activityDone(String actor);

  /// No description provided for @activityFailed.
  ///
  /// In en, this message translates to:
  /// **'{actor} could not finish the task'**
  String activityFailed(String actor);

  /// No description provided for @activityCancelled.
  ///
  /// In en, this message translates to:
  /// **'{actor}\'s task was cancelled'**
  String activityCancelled(String actor);

  /// No description provided for @activityNote.
  ///
  /// In en, this message translates to:
  /// **'{actor} left a note for {target}'**
  String activityNote(String actor, String target);

  /// No description provided for @activityReply.
  ///
  /// In en, this message translates to:
  /// **'{actor} answered {target}'**
  String activityReply(String actor, String target);

  /// No description provided for @activityMessagedUser.
  ///
  /// In en, this message translates to:
  /// **'{actor} wrote to you'**
  String activityMessagedUser(String actor);

  /// No description provided for @activityToday.
  ///
  /// In en, this message translates to:
  /// **'Today'**
  String get activityToday;

  /// No description provided for @activityYesterday.
  ///
  /// In en, this message translates to:
  /// **'Yesterday'**
  String get activityYesterday;

  /// No description provided for @activityDate.
  ///
  /// In en, this message translates to:
  /// **'{day} {month, select, 1{January} 2{February} 3{March} 4{April} 5{May} 6{June} 7{July} 8{August} 9{September} 10{October} 11{November} other{December}} {year}'**
  String activityDate(int day, String month, int year);

  /// No description provided for @orgRemoveTitle.
  ///
  /// In en, this message translates to:
  /// **'Remove {agent}?'**
  String orgRemoveTitle(String agent);

  /// No description provided for @orgRemoveBody.
  ///
  /// In en, this message translates to:
  /// **'{count, plural, =0{} one{Its report goes to report to {goesTo}. } other{Its {count} reports go to report to {goesTo}. }}The conversations stay; this can\'t be undone.'**
  String orgRemoveBody(int count, String goesTo);

  /// No description provided for @orgRemove.
  ///
  /// In en, this message translates to:
  /// **'Remove {agent}'**
  String orgRemove(String agent);

  /// No description provided for @orgNobodyTop.
  ///
  /// In en, this message translates to:
  /// **'nobody (the top of the tree)'**
  String get orgNobodyTop;

  /// No description provided for @badgeDelegates.
  ///
  /// In en, this message translates to:
  /// **'delegates'**
  String get badgeDelegates;

  /// No description provided for @badgeManages.
  ///
  /// In en, this message translates to:
  /// **'manages agents'**
  String get badgeManages;

  /// No description provided for @badgeNotes.
  ///
  /// In en, this message translates to:
  /// **'leaves notes'**
  String get badgeNotes;

  /// No description provided for @badgeTasks.
  ///
  /// In en, this message translates to:
  /// **'schedules tasks'**
  String get badgeTasks;

  /// No description provided for @badgeNoBackground.
  ///
  /// In en, this message translates to:
  /// **'no background work'**
  String get badgeNoBackground;

  /// No description provided for @badgeNoTemp.
  ///
  /// In en, this message translates to:
  /// **'no temporary agents'**
  String get badgeNoTemp;

  /// No description provided for @badgeNoChat.
  ///
  /// In en, this message translates to:
  /// **'cannot start a chat'**
  String get badgeNoChat;

  /// No description provided for @badgeNoModels.
  ///
  /// In en, this message translates to:
  /// **'cannot pick models'**
  String get badgeNoModels;

  /// No description provided for @badgeAutonomy.
  ///
  /// In en, this message translates to:
  /// **'autonomy {level}: {label}'**
  String badgeAutonomy(int level, String label);

  /// No description provided for @autonomyShort1.
  ///
  /// In en, this message translates to:
  /// **'only answers'**
  String get autonomyShort1;

  /// No description provided for @autonomyShort2.
  ///
  /// In en, this message translates to:
  /// **'suggests'**
  String get autonomyShort2;

  /// No description provided for @autonomyShort3.
  ///
  /// In en, this message translates to:
  /// **'asks first'**
  String get autonomyShort3;

  /// No description provided for @autonomyShort4.
  ///
  /// In en, this message translates to:
  /// **'acts alone'**
  String get autonomyShort4;

  /// No description provided for @autonomyShort5.
  ///
  /// In en, this message translates to:
  /// **'manages alone'**
  String get autonomyShort5;

  /// No description provided for @badgeAsksFirst.
  ///
  /// In en, this message translates to:
  /// **'{count, plural, one{asks first: 1 kind of action} other{asks first: {count} kinds of action}}'**
  String badgeAsksFirst(int count);

  /// No description provided for @orgReports.
  ///
  /// In en, this message translates to:
  /// **'{count, plural, one{1 report} other{{count} reports}}'**
  String orgReports(int count);

  /// No description provided for @menuChat.
  ///
  /// In en, this message translates to:
  /// **'Chat'**
  String get menuChat;

  /// No description provided for @menuTasks.
  ///
  /// In en, this message translates to:
  /// **'Tasks'**
  String get menuTasks;

  /// No description provided for @menuEditPosition.
  ///
  /// In en, this message translates to:
  /// **'Edit position'**
  String get menuEditPosition;

  /// No description provided for @menuPowers.
  ///
  /// In en, this message translates to:
  /// **'Powers'**
  String get menuPowers;

  /// No description provided for @menuModels.
  ///
  /// In en, this message translates to:
  /// **'Models it can pick'**
  String get menuModels;

  /// No description provided for @menuAddReport.
  ///
  /// In en, this message translates to:
  /// **'Add a report'**
  String get menuAddReport;

  /// No description provided for @orgHint.
  ///
  /// In en, this message translates to:
  /// **'Who reports to whom. An agent that manages or delegates to others reaches only the ones below it. Anything an agent changes still waits for your yes.'**
  String get orgHint;

  /// No description provided for @orgNone.
  ///
  /// In en, this message translates to:
  /// **'No agents yet.'**
  String get orgNone;

  /// No description provided for @orgNobodyReports.
  ///
  /// In en, this message translates to:
  /// **'Nobody reports to anybody yet: use \"Edit position\" on an agent to pick its superior.'**
  String get orgNobodyReports;

  /// No description provided for @orgAddTop.
  ///
  /// In en, this message translates to:
  /// **'Add an agent at the top'**
  String get orgAddTop;

  /// No description provided for @policiesTitle.
  ///
  /// In en, this message translates to:
  /// **'Model policies'**
  String get policiesTitle;

  /// No description provided for @policiesNone.
  ///
  /// In en, this message translates to:
  /// **'None: an agent that delegates sees only the model ids.'**
  String get policiesNone;

  /// No description provided for @grantsTitle.
  ///
  /// In en, this message translates to:
  /// **'Permissions given with \"always\"'**
  String get grantsTitle;

  /// No description provided for @grantsHintKept.
  ///
  /// In en, this message translates to:
  /// **'They hold per conversation and agent. {ttl, plural, one{Kept in a file, they survive a restart and lapse after 1 day unused (each use renews them).} other{Kept in a file, they survive a restart and lapse after {ttl} days unused (each use renews them).}} Taking one back makes the agent ask again.'**
  String grantsHintKept(int ttl);

  /// No description provided for @grantsHintSession.
  ///
  /// In en, this message translates to:
  /// **'They hold per conversation and agent. They end when the connection closes. Taking one back makes the agent ask again.'**
  String get grantsHintSession;

  /// No description provided for @grantsNone.
  ///
  /// In en, this message translates to:
  /// **'None yet.'**
  String get grantsNone;

  /// No description provided for @grantDefaultAgent.
  ///
  /// In en, this message translates to:
  /// **'default agent'**
  String get grantDefaultAgent;

  /// No description provided for @grantConversation.
  ///
  /// In en, this message translates to:
  /// **'conversation {id}'**
  String grantConversation(String id);

  /// No description provided for @grantUsed.
  ///
  /// In en, this message translates to:
  /// **'used {ago}'**
  String grantUsed(String ago);

  /// No description provided for @grantTakeBack.
  ///
  /// In en, this message translates to:
  /// **'Take back'**
  String get grantTakeBack;

  /// No description provided for @taskControlTitle.
  ///
  /// In en, this message translates to:
  /// **'{action} the task of {agent}'**
  String taskControlTitle(String action, String agent);

  /// No description provided for @taskControlStops.
  ///
  /// In en, this message translates to:
  /// **'Its subtasks stop too.'**
  String get taskControlStops;

  /// No description provided for @taskControlOnly.
  ///
  /// In en, this message translates to:
  /// **'Only a task running on this hub can be controlled.'**
  String get taskControlOnly;

  /// No description provided for @taskAnAgent.
  ///
  /// In en, this message translates to:
  /// **'An agent'**
  String get taskAnAgent;

  /// No description provided for @taskWorking.
  ///
  /// In en, this message translates to:
  /// **'working'**
  String get taskWorking;

  /// No description provided for @taskProgress.
  ///
  /// In en, this message translates to:
  /// **'{finished} of {total} finished ({percent}%) · {parts}'**
  String taskProgress(int finished, int total, int percent, String parts);

  /// No description provided for @taskTok.
  ///
  /// In en, this message translates to:
  /// **'{tokens} tok'**
  String taskTok(String tokens);

  /// No description provided for @taskDetailTask.
  ///
  /// In en, this message translates to:
  /// **'Task'**
  String get taskDetailTask;

  /// No description provided for @taskDetailResult.
  ///
  /// In en, this message translates to:
  /// **'Result'**
  String get taskDetailResult;

  /// No description provided for @taskDetailWhy.
  ///
  /// In en, this message translates to:
  /// **'Why it stopped'**
  String get taskDetailWhy;

  /// No description provided for @taskNoResult.
  ///
  /// In en, this message translates to:
  /// **'{state}: no result yet.'**
  String taskNoResult(String state);

  /// No description provided for @tasksHint.
  ///
  /// In en, this message translates to:
  /// **'Tasks the agents handed each other in the background on this hub, where each one is and what it cost.'**
  String get tasksHint;

  /// No description provided for @tasksOnly.
  ///
  /// In en, this message translates to:
  /// **'Only the tasks of {agent}: the ones it received and the ones it delegated.'**
  String tasksOnly(String agent);

  /// No description provided for @tasksShowAll.
  ///
  /// In en, this message translates to:
  /// **'Show all'**
  String get tasksShowAll;

  /// No description provided for @tasksNoneFor.
  ///
  /// In en, this message translates to:
  /// **'No task involves {agent} yet.'**
  String tasksNoneFor(String agent);

  /// No description provided for @tasksNone.
  ///
  /// In en, this message translates to:
  /// **'Nothing yet. When an agent delegates a task with \"background\", it shows up here.'**
  String get tasksNone;

  /// No description provided for @activityHint.
  ///
  /// In en, this message translates to:
  /// **'What happened among the agents on this hub: who delegated, started and finished what, the notes they left each other and the messages an agent wrote first to you.'**
  String get activityHint;

  /// No description provided for @activityAll.
  ///
  /// In en, this message translates to:
  /// **'All agents'**
  String get activityAll;

  /// No description provided for @activityNothingFor.
  ///
  /// In en, this message translates to:
  /// **'Nothing involves {agent} yet.'**
  String activityNothingFor(String agent);

  /// No description provided for @activityNothing.
  ///
  /// In en, this message translates to:
  /// **'Nothing yet. When agents delegate tasks, leave each other notes or write to you, it shows up here.'**
  String get activityNothing;

  /// No description provided for @chatApprovalTitle.
  ///
  /// In en, this message translates to:
  /// **'Approval needed'**
  String get chatApprovalTitle;

  /// No description provided for @chatApprovalCategory.
  ///
  /// In en, this message translates to:
  /// **'Category: {category} (this agent asks for approval on this)'**
  String chatApprovalCategory(String category);

  /// No description provided for @chatDeny.
  ///
  /// In en, this message translates to:
  /// **'Deny'**
  String get chatDeny;

  /// No description provided for @chatApprove.
  ///
  /// In en, this message translates to:
  /// **'Approve'**
  String get chatApprove;

  /// No description provided for @chatSyncSnack.
  ///
  /// In en, this message translates to:
  /// **'Sync: {message}'**
  String chatSyncSnack(String message);

  /// No description provided for @chatEditTitle.
  ///
  /// In en, this message translates to:
  /// **'Edit message'**
  String get chatEditTitle;

  /// No description provided for @chatSend.
  ///
  /// In en, this message translates to:
  /// **'Send'**
  String get chatSend;

  /// No description provided for @chatEditWarning.
  ///
  /// In en, this message translates to:
  /// **'{count, plural, one{Sending this deletes the message after it, and the threads on it.} other{Sending this deletes the {count} messages after it, and the threads on them.}}'**
  String chatEditWarning(int count);

  /// No description provided for @chatChannelFailed.
  ///
  /// In en, this message translates to:
  /// **'Couldn\'t open the channel: {error}'**
  String chatChannelFailed(String error);

  /// No description provided for @chatFilesTitle.
  ///
  /// In en, this message translates to:
  /// **'Files'**
  String get chatFilesTitle;

  /// No description provided for @chatFilesNone.
  ///
  /// In en, this message translates to:
  /// **'No folder configured yet.'**
  String get chatFilesNone;

  /// No description provided for @chatFilesConfigured.
  ///
  /// In en, this message translates to:
  /// **'Configured folder:\n{uri}'**
  String chatFilesConfigured(String uri);

  /// No description provided for @chatFilesHint.
  ///
  /// In en, this message translates to:
  /// **'Lets the model list and read text files under this folder. Takes effect the next time you connect.'**
  String get chatFilesHint;

  /// No description provided for @chatFilesClear.
  ///
  /// In en, this message translates to:
  /// **'Clear'**
  String get chatFilesClear;

  /// No description provided for @chatFilesChoose.
  ///
  /// In en, this message translates to:
  /// **'Choose folder'**
  String get chatFilesChoose;

  /// No description provided for @chatNewConversation.
  ///
  /// In en, this message translates to:
  /// **'New conversation'**
  String get chatNewConversation;

  /// No description provided for @chatAs.
  ///
  /// In en, this message translates to:
  /// **'as {agent}'**
  String chatAs(String agent);

  /// No description provided for @chatChannelsTooltip.
  ///
  /// In en, this message translates to:
  /// **'Agent channels'**
  String get chatChannelsTooltip;

  /// No description provided for @chatChannelsTooltipNew.
  ///
  /// In en, this message translates to:
  /// **'Agent channels ({count} new)'**
  String chatChannelsTooltipNew(int count);

  /// No description provided for @chatAgentsTooltip.
  ///
  /// In en, this message translates to:
  /// **'Agents'**
  String get chatAgentsTooltip;

  /// No description provided for @chatUsageTooltip.
  ///
  /// In en, this message translates to:
  /// **'Usage'**
  String get chatUsageTooltip;

  /// No description provided for @chatDevicesTooltip.
  ///
  /// In en, this message translates to:
  /// **'Devices'**
  String get chatDevicesTooltip;

  /// No description provided for @chatConversationsTooltip.
  ///
  /// In en, this message translates to:
  /// **'Conversations'**
  String get chatConversationsTooltip;

  /// No description provided for @chatFilesTooltip.
  ///
  /// In en, this message translates to:
  /// **'Files'**
  String get chatFilesTooltip;

  /// No description provided for @chatDisconnect.
  ///
  /// In en, this message translates to:
  /// **'Disconnect'**
  String get chatDisconnect;

  /// No description provided for @chatThreadBack.
  ///
  /// In en, this message translates to:
  /// **'Back to the conversation'**
  String get chatThreadBack;

  /// No description provided for @chatChannelBack.
  ///
  /// In en, this message translates to:
  /// **'Back to the conversations'**
  String get chatChannelBack;

  /// No description provided for @chatWorkBack.
  ///
  /// In en, this message translates to:
  /// **'Back to notes and runs'**
  String get chatWorkBack;

  /// No description provided for @chatRegenerate.
  ///
  /// In en, this message translates to:
  /// **'Regenerate'**
  String get chatRegenerate;

  /// No description provided for @chatTopUp.
  ///
  /// In en, this message translates to:
  /// **'See balance'**
  String get chatTopUp;

  /// No description provided for @chatTopUpLink.
  ///
  /// In en, this message translates to:
  /// **'Top up credit'**
  String get chatTopUpLink;

  /// No description provided for @chatCredit.
  ///
  /// In en, this message translates to:
  /// **'Credit: {amount}'**
  String chatCredit(String amount);

  /// No description provided for @chatCreditEmpty.
  ///
  /// In en, this message translates to:
  /// **'Credit: none left'**
  String get chatCreditEmpty;

  /// No description provided for @folderBarNone.
  ///
  /// In en, this message translates to:
  /// **'Working folder: none'**
  String get folderBarNone;

  /// No description provided for @folderBarTooltip.
  ///
  /// In en, this message translates to:
  /// **'Pick a folder of the hub or of a node for the AI to work in'**
  String get folderBarTooltip;

  /// No description provided for @folderBarClear.
  ///
  /// In en, this message translates to:
  /// **'Remove the folder'**
  String get folderBarClear;

  /// No description provided for @channelsNone.
  ///
  /// In en, this message translates to:
  /// **'No agents configured yet.'**
  String get channelsNone;

  /// No description provided for @channelsAnswering.
  ///
  /// In en, this message translates to:
  /// **'answering…'**
  String get channelsAnswering;

  /// No description provided for @channelsNew.
  ///
  /// In en, this message translates to:
  /// **'new'**
  String get channelsNew;

  /// No description provided for @workNone.
  ///
  /// In en, this message translates to:
  /// **'{agent} has not traded notes with other agents or run on its own yet.'**
  String workNone(String agent);

  /// No description provided for @agentMenuTooltip.
  ///
  /// In en, this message translates to:
  /// **'Agent'**
  String get agentMenuTooltip;

  /// No description provided for @agentMenuNone.
  ///
  /// In en, this message translates to:
  /// **'No agent'**
  String get agentMenuNone;

  /// No description provided for @agentMenuRemoved.
  ///
  /// In en, this message translates to:
  /// **'{agent} (removed)'**
  String agentMenuRemoved(String agent);

  /// No description provided for @attachmentUnsupported.
  ///
  /// In en, this message translates to:
  /// **'📎 {mime} attached (playback not supported here yet)'**
  String attachmentUnsupported(String mime);

  /// No description provided for @attachmentDecodeFailed.
  ///
  /// In en, this message translates to:
  /// **'Could not decode {mime} attachment'**
  String attachmentDecodeFailed(String mime);

  /// No description provided for @attachmentPlayFailed.
  ///
  /// In en, this message translates to:
  /// **'Could not play {mime} attachment'**
  String attachmentPlayFailed(String mime);

  /// No description provided for @inputHint.
  ///
  /// In en, this message translates to:
  /// **'Message'**
  String get inputHint;

  /// No description provided for @usageTitle.
  ///
  /// In en, this message translates to:
  /// **'Usage'**
  String get usageTitle;

  /// No description provided for @usageLoadFailed.
  ///
  /// In en, this message translates to:
  /// **'Couldn\'t load the usage: {error}'**
  String usageLoadFailed(String error);

  /// No description provided for @usageCredit.
  ///
  /// In en, this message translates to:
  /// **'Credits'**
  String get usageCredit;

  /// No description provided for @usageCreditAvailable.
  ///
  /// In en, this message translates to:
  /// **'{amount} available after the calls in progress'**
  String usageCreditAvailable(String amount);

  /// No description provided for @usageCreditEmpty.
  ///
  /// In en, this message translates to:
  /// **'Out of credits. Top up your account to keep using paid models.'**
  String get usageCreditEmpty;

  /// No description provided for @usageCreditTopUp.
  ///
  /// In en, this message translates to:
  /// **'Top up credit'**
  String get usageCreditTopUp;

  /// No description provided for @usageTokens.
  ///
  /// In en, this message translates to:
  /// **'Tokens'**
  String get usageTokens;

  /// No description provided for @usageCalls.
  ///
  /// In en, this message translates to:
  /// **'Model calls'**
  String get usageCalls;

  /// No description provided for @usageSpent.
  ///
  /// In en, this message translates to:
  /// **'Spent, last {window}'**
  String usageSpent(String window);

  /// No description provided for @usageWindowDay.
  ///
  /// In en, this message translates to:
  /// **'24 h'**
  String get usageWindowDay;

  /// No description provided for @usageWindowDays.
  ///
  /// In en, this message translates to:
  /// **'{count} days'**
  String usageWindowDays(int count);

  /// No description provided for @usageWindowHours.
  ///
  /// In en, this message translates to:
  /// **'{count} h'**
  String usageWindowHours(int count);

  /// No description provided for @usageLimits.
  ///
  /// In en, this message translates to:
  /// **'Limits'**
  String get usageLimits;

  /// No description provided for @usageLimitsOff.
  ///
  /// In en, this message translates to:
  /// **'Spending limits are switched off on this hub.'**
  String get usageLimitsOff;

  /// No description provided for @usageLimitsNone.
  ///
  /// In en, this message translates to:
  /// **'No limit is set for you.'**
  String get usageLimitsNone;

  /// No description provided for @usageLimitsNote.
  ///
  /// In en, this message translates to:
  /// **'Only the limits written for you show here. To allow more, ask whoever runs this Warden.'**
  String get usageLimitsNote;

  /// No description provided for @usageByDay.
  ///
  /// In en, this message translates to:
  /// **'By day'**
  String get usageByDay;

  /// No description provided for @usageNoConversation.
  ///
  /// In en, this message translates to:
  /// **'No conversation yet.'**
  String get usageNoConversation;

  /// No description provided for @usageCallsCount.
  ///
  /// In en, this message translates to:
  /// **'{count, plural, one{1 call} other{{count} calls}}'**
  String usageCallsCount(int count);

  /// No description provided for @usageTokensCount.
  ///
  /// In en, this message translates to:
  /// **'{tokens} tokens'**
  String usageTokensCount(String tokens);

  /// No description provided for @usageTokensCost.
  ///
  /// In en, this message translates to:
  /// **'{tokens} tokens · {cost}'**
  String usageTokensCost(String tokens, String cost);

  /// No description provided for @usageByAgent.
  ///
  /// In en, this message translates to:
  /// **'By agent'**
  String get usageByAgent;

  /// No description provided for @usageNoAgent.
  ///
  /// In en, this message translates to:
  /// **'No agent'**
  String get usageNoAgent;

  /// No description provided for @usageByProvider.
  ///
  /// In en, this message translates to:
  /// **'By provider'**
  String get usageByProvider;

  /// No description provided for @usageDefaultProvider.
  ///
  /// In en, this message translates to:
  /// **'Default provider'**
  String get usageDefaultProvider;

  /// No description provided for @usageByCombo.
  ///
  /// In en, this message translates to:
  /// **'By combo'**
  String get usageByCombo;

  /// No description provided for @usageNoCombo.
  ///
  /// In en, this message translates to:
  /// **'No combo'**
  String get usageNoCombo;

  /// No description provided for @usageSpentByCombo.
  ///
  /// In en, this message translates to:
  /// **'Spent by combo, last {window}'**
  String usageSpentByCombo(String window);

  /// No description provided for @usageUnpriced.
  ///
  /// In en, this message translates to:
  /// **'{cost} (+{count} unpriced)'**
  String usageUnpriced(String cost, int count);

  /// No description provided for @usageBucketLine.
  ///
  /// In en, this message translates to:
  /// **'{tokens} tokens · {calls}'**
  String usageBucketLine(String tokens, String calls);

  /// No description provided for @usageLimitTokens.
  ///
  /// In en, this message translates to:
  /// **'{used} of {max} tokens'**
  String usageLimitTokens(String used, String max);

  /// No description provided for @usageLimitCost.
  ///
  /// In en, this message translates to:
  /// **'{used} of {max}'**
  String usageLimitCost(String used, String max);

  /// No description provided for @usageStateOver.
  ///
  /// In en, this message translates to:
  /// **'Used up'**
  String get usageStateOver;

  /// No description provided for @usageStateWarn.
  ///
  /// In en, this message translates to:
  /// **'Close to the limit'**
  String get usageStateWarn;

  /// No description provided for @usageStateOk.
  ///
  /// In en, this message translates to:
  /// **'Plenty left'**
  String get usageStateOk;

  /// No description provided for @usageLimitTitle.
  ///
  /// In en, this message translates to:
  /// **'{id} · last {window}'**
  String usageLimitTitle(String id, String window);

  /// No description provided for @usageLimitState.
  ///
  /// In en, this message translates to:
  /// **'{state} · {percent}% · {parts}'**
  String usageLimitState(String state, int percent, String parts);

  /// No description provided for @invCancelTitle.
  ///
  /// In en, this message translates to:
  /// **'Cancel invite'**
  String get invCancelTitle;

  /// No description provided for @invCancelMessage.
  ///
  /// In en, this message translates to:
  /// **'Cancels the invite for {name}; its code stops working.'**
  String invCancelMessage(String name);

  /// No description provided for @invFill.
  ///
  /// In en, this message translates to:
  /// **'Fill in who it is for and a validity of at least 1 minute.'**
  String get invFill;

  /// No description provided for @invCreateTitle.
  ///
  /// In en, this message translates to:
  /// **'Create invite'**
  String get invCreateTitle;

  /// No description provided for @invCreateMessage.
  ///
  /// In en, this message translates to:
  /// **'The code works once, for {minutes} minutes.'**
  String invCreateMessage(int minutes);

  /// No description provided for @invRotateTitle.
  ///
  /// In en, this message translates to:
  /// **'Change the pairing key'**
  String get invRotateTitle;

  /// No description provided for @invRotateMessage.
  ///
  /// In en, this message translates to:
  /// **'The old key stops opening the hub\'s administration. Devices already paired keep working.'**
  String get invRotateMessage;

  /// No description provided for @invTitle.
  ///
  /// In en, this message translates to:
  /// **'Devices'**
  String get invTitle;

  /// No description provided for @invHint.
  ///
  /// In en, this message translates to:
  /// **'The pairing key pairs only the hub\'s first device. For each other one, make an invite and give the person the code: they paste it where the key would go. It works once.'**
  String get invHint;

  /// No description provided for @invWho.
  ///
  /// In en, this message translates to:
  /// **'Who is it for'**
  String get invWho;

  /// No description provided for @invWhoHint.
  ///
  /// In en, this message translates to:
  /// **'Ana\'s phone'**
  String get invWhoHint;

  /// No description provided for @invMinutes.
  ///
  /// In en, this message translates to:
  /// **'Valid for (minutes)'**
  String get invMinutes;

  /// No description provided for @invCreate.
  ///
  /// In en, this message translates to:
  /// **'Create invite'**
  String get invCreate;

  /// No description provided for @invCancelled.
  ///
  /// In en, this message translates to:
  /// **'Invite for {name} cancelled.'**
  String invCancelled(String name);

  /// No description provided for @invWaiting.
  ///
  /// In en, this message translates to:
  /// **'Invites waiting'**
  String get invWaiting;

  /// No description provided for @invValidUntil.
  ///
  /// In en, this message translates to:
  /// **'valid until {when}'**
  String invValidUntil(String when);

  /// No description provided for @invMade.
  ///
  /// In en, this message translates to:
  /// **'Invite for {name}, valid until {when}. The code shows only now:'**
  String invMade(String name, String when);

  /// No description provided for @invNewKey.
  ///
  /// In en, this message translates to:
  /// **'New pairing key, shown only now:'**
  String get invNewKey;

  /// No description provided for @memberOrgNone.
  ///
  /// In en, this message translates to:
  /// **'The workspace\'s owner hasn\'t given you access to the organization of the agents.'**
  String get memberOrgNone;

  /// No description provided for @memberOrgEdit.
  ///
  /// In en, this message translates to:
  /// **'Who reports to whom among the workspace\'s agents. The owner let you change the hierarchy: the role and the superior of an agent, a new report, a removal. What the agents may do is the owner\'s.'**
  String get memberOrgEdit;

  /// No description provided for @memberOrgView.
  ///
  /// In en, this message translates to:
  /// **'Who reports to whom among the workspace\'s agents. You can look at the tree; changing it is the owner\'s.'**
  String get memberOrgView;

  /// No description provided for @skillsTitle.
  ///
  /// In en, this message translates to:
  /// **'Skills'**
  String get skillsTitle;

  /// No description provided for @skillsDeleteTitle.
  ///
  /// In en, this message translates to:
  /// **'Delete \'{name}\'?'**
  String skillsDeleteTitle(String name);

  /// No description provided for @skillsRejectTitle.
  ///
  /// In en, this message translates to:
  /// **'Reject \'{name}\'?'**
  String skillsRejectTitle(String name);

  /// No description provided for @skillsDeleteBody.
  ///
  /// In en, this message translates to:
  /// **'This removes the skill file and can\'t be undone.'**
  String get skillsDeleteBody;

  /// No description provided for @skillsReject.
  ///
  /// In en, this message translates to:
  /// **'Reject'**
  String get skillsReject;

  /// No description provided for @skillsAccept.
  ///
  /// In en, this message translates to:
  /// **'Accept'**
  String get skillsAccept;

  /// No description provided for @skillsSeeChanges.
  ///
  /// In en, this message translates to:
  /// **'See what changes in {name}'**
  String skillsSeeChanges(String name);

  /// No description provided for @skillsNoChange.
  ///
  /// In en, this message translates to:
  /// **'No change in the instruction text.'**
  String get skillsNoChange;

  /// No description provided for @skillsSuggested.
  ///
  /// In en, this message translates to:
  /// **'Suggested'**
  String get skillsSuggested;

  /// No description provided for @skillsChangeTo.
  ///
  /// In en, this message translates to:
  /// **'Change to {name}'**
  String skillsChangeTo(String name);

  /// No description provided for @skillsFrom.
  ///
  /// In en, this message translates to:
  /// **'From: {origin}'**
  String skillsFrom(String origin);

  /// No description provided for @skillsNew.
  ///
  /// In en, this message translates to:
  /// **'New skill'**
  String get skillsNew;

  /// No description provided for @skillsEdit.
  ///
  /// In en, this message translates to:
  /// **'Edit skill'**
  String get skillsEdit;

  /// No description provided for @skillsNone.
  ///
  /// In en, this message translates to:
  /// **'No skills yet. Create one here, or ask the AI to write one in chat — they sync with the rest of the vault.'**
  String get skillsNone;

  /// No description provided for @skillsSuggestedTitle.
  ///
  /// In en, this message translates to:
  /// **'Suggested by the AI'**
  String get skillsSuggestedTitle;

  /// No description provided for @skillsSuggestedNote.
  ///
  /// In en, this message translates to:
  /// **'Not active yet — the AI only uses a suggestion after you accept it.'**
  String get skillsSuggestedNote;

  /// No description provided for @skillsYours.
  ///
  /// In en, this message translates to:
  /// **'Your skills'**
  String get skillsYours;

  /// No description provided for @skillsNoDescription.
  ///
  /// In en, this message translates to:
  /// **'(no description)'**
  String get skillsNoDescription;

  /// No description provided for @skillsDeleteTooltip.
  ///
  /// In en, this message translates to:
  /// **'Delete {name}'**
  String skillsDeleteTooltip(String name);

  /// No description provided for @skillsName.
  ///
  /// In en, this message translates to:
  /// **'Name'**
  String get skillsName;

  /// No description provided for @skillsNameHelper.
  ///
  /// In en, this message translates to:
  /// **'Lowercase letters, digits and hyphens — it becomes the file name.'**
  String get skillsNameHelper;

  /// No description provided for @skillsDescription.
  ///
  /// In en, this message translates to:
  /// **'Description'**
  String get skillsDescription;

  /// No description provided for @skillsDescriptionHelper.
  ///
  /// In en, this message translates to:
  /// **'When to use it — the AI reads this every turn.'**
  String get skillsDescriptionHelper;

  /// No description provided for @skillsInstructions.
  ///
  /// In en, this message translates to:
  /// **'Instructions'**
  String get skillsInstructions;

  /// No description provided for @skillsAcceptThis.
  ///
  /// In en, this message translates to:
  /// **'Accept this skill'**
  String get skillsAcceptThis;

  /// No description provided for @skillsAcceptThisHint.
  ///
  /// In en, this message translates to:
  /// **'Off: it stays a suggestion and the AI still ignores it.'**
  String get skillsAcceptThisHint;

  /// No description provided for @skillsSaving.
  ///
  /// In en, this message translates to:
  /// **'Saving…'**
  String get skillsSaving;

  /// No description provided for @skillsFilesTitle.
  ///
  /// In en, this message translates to:
  /// **'Attached files'**
  String get skillsFilesTitle;

  /// No description provided for @skillsFilesHint.
  ///
  /// In en, this message translates to:
  /// **'Text files (up to 64 KB, {max} per skill) the AI can read when it uses this skill. Attaching one with the same name replaces it.'**
  String skillsFilesHint(int max);

  /// No description provided for @skillsFilesNone.
  ///
  /// In en, this message translates to:
  /// **'No attached files.'**
  String get skillsFilesNone;

  /// No description provided for @skillsFileSize.
  ///
  /// In en, this message translates to:
  /// **'{size} bytes'**
  String skillsFileSize(int size);

  /// No description provided for @skillsFileAttach.
  ///
  /// In en, this message translates to:
  /// **'Attach a file'**
  String get skillsFileAttach;

  /// No description provided for @skillsFileNameLabel.
  ///
  /// In en, this message translates to:
  /// **'File name'**
  String get skillsFileNameLabel;

  /// No description provided for @skillsFileTextLabel.
  ///
  /// In en, this message translates to:
  /// **'Text'**
  String get skillsFileTextLabel;

  /// No description provided for @skillsFileAttachConfirm.
  ///
  /// In en, this message translates to:
  /// **'Attach'**
  String get skillsFileAttachConfirm;

  /// No description provided for @skillsFileView.
  ///
  /// In en, this message translates to:
  /// **'View {name}'**
  String skillsFileView(String name);

  /// No description provided for @skillsFileHide.
  ///
  /// In en, this message translates to:
  /// **'Hide {name}'**
  String skillsFileHide(String name);

  /// No description provided for @skillsFileRemove.
  ///
  /// In en, this message translates to:
  /// **'Remove {name}'**
  String skillsFileRemove(String name);

  /// No description provided for @skillsFileRemoveTitle.
  ///
  /// In en, this message translates to:
  /// **'Remove \'{name}\'?'**
  String skillsFileRemoveTitle(String name);

  /// No description provided for @skillsFileNameLength.
  ///
  /// In en, this message translates to:
  /// **'The file name must be 1 to 64 characters.'**
  String get skillsFileNameLength;

  /// No description provided for @skillsFileNameChars.
  ///
  /// In en, this message translates to:
  /// **'The file name may only use letters, digits, dot, dash and underscore.'**
  String get skillsFileNameChars;

  /// No description provided for @skillsFileNameDot.
  ///
  /// In en, this message translates to:
  /// **'The file name can\'t start with a dot.'**
  String get skillsFileNameDot;

  /// No description provided for @skillsFileTooBig.
  ///
  /// In en, this message translates to:
  /// **'The text is bigger than 64 KB.'**
  String get skillsFileTooBig;

  /// No description provided for @skillsFileNotText.
  ///
  /// In en, this message translates to:
  /// **'The text can\'t hold a NUL character.'**
  String get skillsFileNotText;

  /// No description provided for @skillsFileLimit.
  ///
  /// In en, this message translates to:
  /// **'A skill takes at most {max} files; remove one first.'**
  String skillsFileLimit(int max);

  /// No description provided for @skillsFileFailed.
  ///
  /// In en, this message translates to:
  /// **'Attached file failed: {error}'**
  String skillsFileFailed(String error);

  /// No description provided for @skillsDraftLabel.
  ///
  /// In en, this message translates to:
  /// **'Describe the skill and the AI writes a draft'**
  String get skillsDraftLabel;

  /// No description provided for @skillsDraftButton.
  ///
  /// In en, this message translates to:
  /// **'Write a draft'**
  String get skillsDraftButton;

  /// No description provided for @skillsDrafting.
  ///
  /// In en, this message translates to:
  /// **'Writing…'**
  String get skillsDrafting;

  /// No description provided for @skillsDraftHint.
  ///
  /// In en, this message translates to:
  /// **'A draft is not saved: review it below, then save. It spends tokens like a chat message.'**
  String get skillsDraftHint;

  /// No description provided for @skillsDraftFailed.
  ///
  /// In en, this message translates to:
  /// **'Failed to write the draft: {error}'**
  String skillsDraftFailed(String error);

  /// No description provided for @skillsGallery.
  ///
  /// In en, this message translates to:
  /// **'Gallery'**
  String get skillsGallery;

  /// No description provided for @skillsGalleryIntro.
  ///
  /// In en, this message translates to:
  /// **'Ready-made skills that come with Warden. Installing copies the skill into your vault, where you can edit it like any other. Nothing is downloaded.'**
  String get skillsGalleryIntro;

  /// No description provided for @skillsGalleryInstalled.
  ///
  /// In en, this message translates to:
  /// **'Installed'**
  String get skillsGalleryInstalled;

  /// No description provided for @skillsInstall.
  ///
  /// In en, this message translates to:
  /// **'Install'**
  String get skillsInstall;

  /// No description provided for @skillsInstalling.
  ///
  /// In en, this message translates to:
  /// **'Installing…'**
  String get skillsInstalling;

  /// No description provided for @skillsUpdate.
  ///
  /// In en, this message translates to:
  /// **'Update'**
  String get skillsUpdate;

  /// No description provided for @skillsUpdating.
  ///
  /// In en, this message translates to:
  /// **'Updating…'**
  String get skillsUpdating;

  /// No description provided for @skillsUpdateAvailable.
  ///
  /// In en, this message translates to:
  /// **'A newer version is available; yours is untouched'**
  String get skillsUpdateAvailable;

  /// No description provided for @skillsReplaceMine.
  ///
  /// In en, this message translates to:
  /// **'Replace mine'**
  String get skillsReplaceMine;

  /// No description provided for @skillsKeepMine.
  ///
  /// In en, this message translates to:
  /// **'Keep mine'**
  String get skillsKeepMine;

  /// No description provided for @skillsOtherSameName.
  ///
  /// In en, this message translates to:
  /// **'You have another skill with this name'**
  String get skillsOtherSameName;

  /// No description provided for @skillsUseGallery.
  ///
  /// In en, this message translates to:
  /// **'Use the gallery\'s'**
  String get skillsUseGallery;

  /// No description provided for @skillsViewInstructions.
  ///
  /// In en, this message translates to:
  /// **'View the instructions'**
  String get skillsViewInstructions;

  /// No description provided for @skillsInstallFailed.
  ///
  /// In en, this message translates to:
  /// **'Failed to install the skill: {error}'**
  String skillsInstallFailed(String error);

  /// No description provided for @diffGapOne.
  ///
  /// In en, this message translates to:
  /// **'… 1 identical line'**
  String get diffGapOne;

  /// No description provided for @diffGapMany.
  ///
  /// In en, this message translates to:
  /// **'… {count} identical lines'**
  String diffGapMany(int count);

  /// No description provided for @syncTitle.
  ///
  /// In en, this message translates to:
  /// **'Warden — Sync'**
  String get syncTitle;

  /// No description provided for @syncNothingToSend.
  ///
  /// In en, this message translates to:
  /// **'Nothing to send — vault and config already match the last Send.'**
  String get syncNothingToSend;

  /// No description provided for @syncShowCode.
  ///
  /// In en, this message translates to:
  /// **'Show pairing code'**
  String get syncShowCode;

  /// No description provided for @syncWaitingDevice.
  ///
  /// In en, this message translates to:
  /// **'Waiting for another device…'**
  String get syncWaitingDevice;

  /// No description provided for @syncPaired.
  ///
  /// In en, this message translates to:
  /// **'Paired successfully!'**
  String get syncPaired;

  /// No description provided for @syncIntro.
  ///
  /// In en, this message translates to:
  /// **'Syncs the vault and config.toml across your devices via Arweave, paid by the TruthID app. Everything is encrypted on this device before it leaves — neither TruthID nor Arweave ever see the content in plain text.'**
  String get syncIntro;

  /// No description provided for @syncSetUp.
  ///
  /// In en, this message translates to:
  /// **'Set up'**
  String get syncSetUp;

  /// No description provided for @syncSetUpHint.
  ///
  /// In en, this message translates to:
  /// **'First device? Initialize a fresh key. Already have another device with sync set up? Ask it to show a pairing code (below) instead.'**
  String get syncSetUpHint;

  /// No description provided for @syncInit.
  ///
  /// In en, this message translates to:
  /// **'Initialize sync on this device'**
  String get syncInit;

  /// No description provided for @syncSendPull.
  ///
  /// In en, this message translates to:
  /// **'Send / Pull'**
  String get syncSendPull;

  /// No description provided for @syncSend.
  ///
  /// In en, this message translates to:
  /// **'Send'**
  String get syncSend;

  /// No description provided for @syncPull.
  ///
  /// In en, this message translates to:
  /// **'Pull'**
  String get syncPull;

  /// No description provided for @syncSent.
  ///
  /// In en, this message translates to:
  /// **'Sent — tx {tx} ({files} file(s)).'**
  String syncSent(String tx, int files);

  /// No description provided for @syncPulled.
  ///
  /// In en, this message translates to:
  /// **'Pull complete — {written} written, {deleted} deleted{config}.'**
  String syncPulled(int written, int deleted, String config);

  /// No description provided for @syncConfigUpdated.
  ///
  /// In en, this message translates to:
  /// **', config.toml updated'**
  String get syncConfigUpdated;

  /// No description provided for @syncPairDevice.
  ///
  /// In en, this message translates to:
  /// **'Pair a device'**
  String get syncPairDevice;

  /// No description provided for @syncShowThisCode.
  ///
  /// In en, this message translates to:
  /// **'Show this code on the device you want to pair.'**
  String get syncShowThisCode;

  /// No description provided for @syncHaveCode.
  ///
  /// In en, this message translates to:
  /// **'Have a code shown on another device? Enter it here.'**
  String get syncHaveCode;

  /// No description provided for @syncCodeLabel.
  ///
  /// In en, this message translates to:
  /// **'Pairing code'**
  String get syncCodeLabel;

  /// No description provided for @syncHostLabel.
  ///
  /// In en, this message translates to:
  /// **'Other device\'s IP (optional)'**
  String get syncHostLabel;

  /// No description provided for @syncHostHint.
  ///
  /// In en, this message translates to:
  /// **'e.g. a Tailscale IP for a hub on a VPS — without it, only the local network is searched'**
  String get syncHostHint;

  /// No description provided for @syncPair.
  ///
  /// In en, this message translates to:
  /// **'Pair'**
  String get syncPair;

  /// No description provided for @syncNever.
  ///
  /// In en, this message translates to:
  /// **'never'**
  String get syncNever;

  /// No description provided for @syncStatus.
  ///
  /// In en, this message translates to:
  /// **'Status'**
  String get syncStatus;

  /// No description provided for @syncStatusPaired.
  ///
  /// In en, this message translates to:
  /// **'Paired'**
  String get syncStatusPaired;

  /// No description provided for @syncYes.
  ///
  /// In en, this message translates to:
  /// **'Yes'**
  String get syncYes;

  /// No description provided for @syncNo.
  ///
  /// In en, this message translates to:
  /// **'No'**
  String get syncNo;

  /// No description provided for @syncOwner.
  ///
  /// In en, this message translates to:
  /// **'Owner address (Arweave)'**
  String get syncOwner;

  /// No description provided for @syncLast.
  ///
  /// In en, this message translates to:
  /// **'Last synced'**
  String get syncLast;

  /// No description provided for @syncPending.
  ///
  /// In en, this message translates to:
  /// **'Pending'**
  String get syncPending;

  /// No description provided for @syncPendingValue.
  ///
  /// In en, this message translates to:
  /// **'{files} file(s){config}'**
  String syncPendingValue(int files, String config);

  /// No description provided for @syncPlusConfig.
  ///
  /// In en, this message translates to:
  /// **' + config.toml'**
  String get syncPlusConfig;

  /// No description provided for @syncScan.
  ///
  /// In en, this message translates to:
  /// **'Scan with the TruthID app to approve and publish ({files} file(s){config}).'**
  String syncScan(int files, String config);

  /// No description provided for @syncWaitingApproval.
  ///
  /// In en, this message translates to:
  /// **'Waiting for approval…'**
  String get syncWaitingApproval;

  /// No description provided for @acctCodeNewTitle.
  ///
  /// In en, this message translates to:
  /// **'Your new recovery code'**
  String get acctCodeNewTitle;

  /// No description provided for @acctCodeTitle.
  ///
  /// In en, this message translates to:
  /// **'Your data is now encrypted'**
  String get acctCodeTitle;

  /// No description provided for @acctCodeBodyNew.
  ///
  /// In en, this message translates to:
  /// **'The old code stopped working. Keep this one: it is the only way to recover everything if you forget your password, or if whoever runs the hub resets it.'**
  String get acctCodeBodyNew;

  /// No description provided for @acctCodeBody.
  ///
  /// In en, this message translates to:
  /// **'Keep this code: it is the only way to recover everything if you forget your password, or if whoever runs the hub resets it.'**
  String get acctCodeBody;

  /// No description provided for @acctCodeOnce.
  ///
  /// In en, this message translates to:
  /// **'It is shown only this once, and nobody on the hub can see it afterwards — not even whoever runs it. Write it down somewhere safe, away from this phone.'**
  String get acctCodeOnce;

  /// No description provided for @acctCodeSaved.
  ///
  /// In en, this message translates to:
  /// **'I saved the code somewhere safe'**
  String get acctCodeSaved;

  /// No description provided for @acctContinue.
  ///
  /// In en, this message translates to:
  /// **'Continue'**
  String get acctContinue;

  /// No description provided for @acctPasswordShort.
  ///
  /// In en, this message translates to:
  /// **'The new password needs at least {min} characters.'**
  String acctPasswordShort(int min);

  /// No description provided for @acctPasswordMismatch.
  ///
  /// In en, this message translates to:
  /// **'The two new passwords don\'t match.'**
  String get acctPasswordMismatch;

  /// No description provided for @acctNeedCode.
  ///
  /// In en, this message translates to:
  /// **'Give your recovery code to keep your data.'**
  String get acctNeedCode;

  /// No description provided for @acctWrongProvisional.
  ///
  /// In en, this message translates to:
  /// **'The provisional password is wrong.'**
  String get acctWrongProvisional;

  /// No description provided for @acctWrongCurrent.
  ///
  /// In en, this message translates to:
  /// **'The current password is wrong.'**
  String get acctWrongCurrent;

  /// No description provided for @acctChooseTitle.
  ///
  /// In en, this message translates to:
  /// **'Choose your password'**
  String get acctChooseTitle;

  /// No description provided for @acctChangeTitle.
  ///
  /// In en, this message translates to:
  /// **'Change your password'**
  String get acctChangeTitle;

  /// No description provided for @acctHi.
  ///
  /// In en, this message translates to:
  /// **'Hi {name}. Before you start, replace the provisional password with one of your own.'**
  String acctHi(String name);

  /// No description provided for @acctProvisional.
  ///
  /// In en, this message translates to:
  /// **'Provisional password'**
  String get acctProvisional;

  /// No description provided for @acctCurrent.
  ///
  /// In en, this message translates to:
  /// **'Current password'**
  String get acctCurrent;

  /// No description provided for @acctRecoveryCode.
  ///
  /// In en, this message translates to:
  /// **'Recovery code'**
  String get acctRecoveryCode;

  /// No description provided for @acctRecoveryHelper.
  ///
  /// In en, this message translates to:
  /// **'Whoever runs the hub reset your password. Your data only comes back with the code you wrote down.'**
  String get acctRecoveryHelper;

  /// No description provided for @acctNewPassword.
  ///
  /// In en, this message translates to:
  /// **'New password'**
  String get acctNewPassword;

  /// No description provided for @acctNewPasswordAgain.
  ///
  /// In en, this message translates to:
  /// **'New password again'**
  String get acctNewPasswordAgain;

  /// No description provided for @acctWrongThat.
  ///
  /// In en, this message translates to:
  /// **'That password is wrong.'**
  String get acctWrongThat;

  /// No description provided for @acctPolicyTitle.
  ///
  /// In en, this message translates to:
  /// **'Who can help recover your data changed'**
  String get acctPolicyTitle;

  /// No description provided for @acctPolicyCompany.
  ///
  /// In en, this message translates to:
  /// **'Whoever runs the hub can recover your data alone, with their recovery key. Every recovery is recorded and you are told.'**
  String get acctPolicyCompany;

  /// No description provided for @acctPolicyConsent.
  ///
  /// In en, this message translates to:
  /// **'Whoever runs the hub can recover your data only together with your recovery code: neither opens it alone.'**
  String get acctPolicyConsent;

  /// No description provided for @acctPolicyToday.
  ///
  /// In en, this message translates to:
  /// **'Today your data follows the previous rule; it only follows this one if you accept.'**
  String get acctPolicyToday;

  /// No description provided for @acctPolicyKeep.
  ///
  /// In en, this message translates to:
  /// **'Keep in mind: whoever controls the machine the hub runs on can always, technically, see what the agent sees while it works. The record and the notice do not protect against someone editing the hub\'s files.'**
  String get acctPolicyKeep;

  /// No description provided for @acctPolicyPassword.
  ///
  /// In en, this message translates to:
  /// **'Your password, to accept'**
  String get acctPolicyPassword;

  /// No description provided for @acctNotNow.
  ///
  /// In en, this message translates to:
  /// **'Not now'**
  String get acctNotNow;

  /// No description provided for @acctAccept.
  ///
  /// In en, this message translates to:
  /// **'Accept'**
  String get acctAccept;

  /// No description provided for @acctRecoveredTitle.
  ///
  /// In en, this message translates to:
  /// **'Your data was recovered'**
  String get acctRecoveredTitle;

  /// No description provided for @acctRecoveredBody.
  ///
  /// In en, this message translates to:
  /// **'Whoever runs the hub recovered your data, with their recovery key, and you signed in just now with the provisional password they gave you.'**
  String get acctRecoveredBody;

  /// No description provided for @acctRecoveredCompany.
  ///
  /// In en, this message translates to:
  /// **'company recovery'**
  String get acctRecoveredCompany;

  /// No description provided for @acctRecoveredConsent.
  ///
  /// In en, this message translates to:
  /// **'recovery with your consent'**
  String get acctRecoveredConsent;

  /// No description provided for @acctRecoveredNotYou.
  ///
  /// In en, this message translates to:
  /// **'If it wasn\'t you who asked, tell whoever runs the hub and change your password.'**
  String get acctRecoveredNotYou;

  /// No description provided for @acctGotIt.
  ///
  /// In en, this message translates to:
  /// **'Got it'**
  String get acctGotIt;

  /// No description provided for @acctNewCodeTitle.
  ///
  /// In en, this message translates to:
  /// **'New recovery code'**
  String get acctNewCodeTitle;

  /// No description provided for @acctNewCodeHint.
  ///
  /// In en, this message translates to:
  /// **'The old code stops working. Type your password to get a new one.'**
  String get acctNewCodeHint;

  /// No description provided for @acctTitle.
  ///
  /// In en, this message translates to:
  /// **'Account'**
  String get acctTitle;

  /// No description provided for @acctEncrypted.
  ///
  /// In en, this message translates to:
  /// **'Your data is encrypted on the hub'**
  String get acctEncrypted;

  /// No description provided for @acctNotEncrypted.
  ///
  /// In en, this message translates to:
  /// **'Your data is not encrypted yet — it is once you sign in with your password'**
  String get acctNotEncrypted;

  /// No description provided for @acctChangePassword.
  ///
  /// In en, this message translates to:
  /// **'Change password'**
  String get acctChangePassword;

  /// No description provided for @acctGetNewCode.
  ///
  /// In en, this message translates to:
  /// **'Get a new recovery code'**
  String get acctGetNewCode;

  /// No description provided for @acctOldStops.
  ///
  /// In en, this message translates to:
  /// **'The old one stops working'**
  String get acctOldStops;

  /// No description provided for @acctLinkTruthid.
  ///
  /// In en, this message translates to:
  /// **'Link my TruthID'**
  String get acctLinkTruthid;

  /// No description provided for @acctTruthidIs.
  ///
  /// In en, this message translates to:
  /// **'TruthID: @{name}'**
  String acctTruthidIs(String name);

  /// No description provided for @acctLinkHint.
  ///
  /// In en, this message translates to:
  /// **'With the invite code whoever runs the hub gave you'**
  String get acctLinkHint;

  /// No description provided for @acctLinkedHint.
  ///
  /// In en, this message translates to:
  /// **'To change it, ask whoever runs the hub for a new invite'**
  String get acctLinkedHint;

  /// No description provided for @acctPassword.
  ///
  /// In en, this message translates to:
  /// **'Password'**
  String get acctPassword;

  /// No description provided for @acctInviteCode.
  ///
  /// In en, this message translates to:
  /// **'Invite code'**
  String get acctInviteCode;

  /// No description provided for @acctUsername.
  ///
  /// In en, this message translates to:
  /// **'My TruthID username'**
  String get acctUsername;

  /// No description provided for @acctLink.
  ///
  /// In en, this message translates to:
  /// **'Link'**
  String get acctLink;

  /// No description provided for @notifChannel.
  ///
  /// In en, this message translates to:
  /// **'Chat messages'**
  String get notifChannel;

  /// No description provided for @notifChannelDesc.
  ///
  /// In en, this message translates to:
  /// **'Notifies you when Warden replies while the app isn\'t in the foreground'**
  String get notifChannelDesc;

  /// No description provided for @notifAgentChannel.
  ///
  /// In en, this message translates to:
  /// **'Agent messages'**
  String get notifAgentChannel;

  /// No description provided for @notifAgentChannelDesc.
  ///
  /// In en, this message translates to:
  /// **'Notifies you when an agent writes to you in its channel'**
  String get notifAgentChannelDesc;

  /// No description provided for @notifError.
  ///
  /// In en, this message translates to:
  /// **'{server} — Error'**
  String notifError(String server);

  /// No description provided for @notifApproval.
  ///
  /// In en, this message translates to:
  /// **'{server} — Approval needed'**
  String notifApproval(String server);

  /// No description provided for @bucketLast7.
  ///
  /// In en, this message translates to:
  /// **'Previous 7 days'**
  String get bucketLast7;

  /// No description provided for @bucketLast30.
  ///
  /// In en, this message translates to:
  /// **'Previous 30 days'**
  String get bucketLast30;

  /// No description provided for @bucketOlder.
  ///
  /// In en, this message translates to:
  /// **'Older'**
  String get bucketOlder;

  /// No description provided for @drawerRenameTitle.
  ///
  /// In en, this message translates to:
  /// **'Rename conversation'**
  String get drawerRenameTitle;

  /// No description provided for @drawerDeleteTitle.
  ///
  /// In en, this message translates to:
  /// **'Delete conversation?'**
  String get drawerDeleteTitle;

  /// No description provided for @drawerDeleteBody.
  ///
  /// In en, this message translates to:
  /// **'\"{title}\" will be deleted from the hub. This can\'t be undone.'**
  String drawerDeleteBody(String title);

  /// No description provided for @drawerUntitled.
  ///
  /// In en, this message translates to:
  /// **'Untitled'**
  String get drawerUntitled;

  /// No description provided for @drawerAnswering.
  ///
  /// In en, this message translates to:
  /// **'Answering…'**
  String get drawerAnswering;

  /// No description provided for @drawerActions.
  ///
  /// In en, this message translates to:
  /// **'Conversation actions'**
  String get drawerActions;

  /// No description provided for @drawerUnpin.
  ///
  /// In en, this message translates to:
  /// **'Unpin'**
  String get drawerUnpin;

  /// No description provided for @drawerPin.
  ///
  /// In en, this message translates to:
  /// **'Pin to the top'**
  String get drawerPin;

  /// No description provided for @drawerUnarchive.
  ///
  /// In en, this message translates to:
  /// **'Unarchive'**
  String get drawerUnarchive;

  /// No description provided for @drawerArchive.
  ///
  /// In en, this message translates to:
  /// **'Archive'**
  String get drawerArchive;

  /// No description provided for @drawerRename.
  ///
  /// In en, this message translates to:
  /// **'Rename'**
  String get drawerRename;

  /// No description provided for @drawerNew.
  ///
  /// In en, this message translates to:
  /// **'New conversation'**
  String get drawerNew;

  /// No description provided for @drawerNone.
  ///
  /// In en, this message translates to:
  /// **'No conversations yet.'**
  String get drawerNone;

  /// No description provided for @drawerPinned.
  ///
  /// In en, this message translates to:
  /// **'Pinned'**
  String get drawerPinned;

  /// No description provided for @drawerArchived.
  ///
  /// In en, this message translates to:
  /// **'Archived ({count})'**
  String drawerArchived(int count);

  /// No description provided for @bannerDisconnected.
  ///
  /// In en, this message translates to:
  /// **'Disconnected'**
  String get bannerDisconnected;

  /// No description provided for @bannerDisconnectedWhy.
  ///
  /// In en, this message translates to:
  /// **'Disconnected: {reason}'**
  String bannerDisconnectedWhy(String reason);

  /// No description provided for @bannerConnecting.
  ///
  /// In en, this message translates to:
  /// **'Connecting…'**
  String get bannerConnecting;

  /// No description provided for @bannerError.
  ///
  /// In en, this message translates to:
  /// **'Connection error: {message}'**
  String bannerError(String message);

  /// No description provided for @liveStop.
  ///
  /// In en, this message translates to:
  /// **'Stop'**
  String get liveStop;

  /// No description provided for @thinking.
  ///
  /// In en, this message translates to:
  /// **'Thinking…'**
  String get thinking;

  /// No description provided for @threadReply.
  ///
  /// In en, this message translates to:
  /// **'Reply in thread'**
  String get threadReply;

  /// No description provided for @threadReplies.
  ///
  /// In en, this message translates to:
  /// **'{count, plural, one{1 reply} other{{count} replies}}'**
  String threadReplies(int count);

  /// No description provided for @arcaPairTitle.
  ///
  /// In en, this message translates to:
  /// **'Pair with arca'**
  String get arcaPairTitle;

  /// No description provided for @arcaPairOpen.
  ///
  /// In en, this message translates to:
  /// **'Pair with arca'**
  String get arcaPairOpen;

  /// No description provided for @arcaPairGrantIntro.
  ///
  /// In en, this message translates to:
  /// **'Hands this device\'s vault key to a new device that is waiting for it. Pick the new device, type the code it shows, then type the fingerprint and head code shown here on the new device (or the fingerprint and \'none\' when it shows none).'**
  String get arcaPairGrantIntro;

  /// No description provided for @arcaPairChooseOffer.
  ///
  /// In en, this message translates to:
  /// **'Which device is waiting for the key? Pick the one you are setting up.'**
  String get arcaPairChooseOffer;

  /// No description provided for @arcaPairAskOfferCode.
  ///
  /// In en, this message translates to:
  /// **'Type the code the new device shows. Do not copy and paste it: typing it is what ties the key to the device you are looking at.'**
  String get arcaPairAskOfferCode;

  /// No description provided for @arcaPairOfferCodeLabel.
  ///
  /// In en, this message translates to:
  /// **'Code'**
  String get arcaPairOfferCodeLabel;

  /// No description provided for @arcaPairGranted.
  ///
  /// In en, this message translates to:
  /// **'Key sent. Now type this fingerprint and head code on the new device (or the fingerprint and 'none' when it shows none):'**
  String get arcaPairGranted;

  /// No description provided for @arcaPairErrNoOffers.
  ///
  /// In en, this message translates to:
  /// **'No new device is waiting for a key. Start the pairing on the new device first.'**
  String get arcaPairErrNoOffers;

  /// No description provided for @arcaPairErrNoKey.
  ///
  /// In en, this message translates to:
  /// **'This device has no vault key to hand over.'**
  String get arcaPairErrNoKey;

  /// No description provided for @arcaPairErrCodeMismatch.
  ///
  /// In en, this message translates to:
  /// **'That code does not match the device you picked. Nothing was sent. Check the code on the new device.'**
  String get arcaPairErrCodeMismatch;

  /// No description provided for @arcaPairErrNoOffer.
  ///
  /// In en, this message translates to:
  /// **'The new device\'s offer is gone from the hub. Ask it to start again.'**
  String get arcaPairErrNoOffer;

  /// No description provided for @arcaPairIntro.
  ///
  /// In en, this message translates to:
  /// **'Gives this device the vault key from another device that already has it. You will read a code here and type it on the other device, then type the fingerprint and head code that device shows back here (or the fingerprint and 'none' when it shows none).'**
  String get arcaPairIntro;

  /// No description provided for @arcaPairStart.
  ///
  /// In en, this message translates to:
  /// **'Start pairing'**
  String get arcaPairStart;

  /// No description provided for @arcaPairNoHub.
  ///
  /// In en, this message translates to:
  /// **'Connect to a hub first (Connection screen), using a device the hub has already approved.'**
  String get arcaPairNoHub;

  /// No description provided for @arcaPairShowCode.
  ///
  /// In en, this message translates to:
  /// **'Type this code on the other device:'**
  String get arcaPairShowCode;

  /// No description provided for @arcaPairWaiting.
  ///
  /// In en, this message translates to:
  /// **'Waiting for the other device…'**
  String get arcaPairWaiting;

  /// No description provided for @arcaPairAskFingerprint.
  ///
  /// In en, this message translates to:
  /// **'Now type the fingerprint and head code the other device shows (or the fingerprint and 'none' when it shows none). Do not copy and paste: typing them is what protects you from a hub that swaps the key or shows an older vault.'**
  String get arcaPairAskFingerprint;

  /// No description provided for @arcaPairFingerprintLabel.
  ///
  /// In en, this message translates to:
  /// **'Fingerprint and head code'**
  String get arcaPairFingerprintLabel;

  /// No description provided for @arcaPairConfirm.
  ///
  /// In en, this message translates to:
  /// **'Confirm'**
  String get arcaPairConfirm;

  /// No description provided for @arcaPairCancel.
  ///
  /// In en, this message translates to:
  /// **'Cancel pairing'**
  String get arcaPairCancel;

  /// No description provided for @arcaPairDone.
  ///
  /// In en, this message translates to:
  /// **'Paired: this device now has the vault key.'**
  String get arcaPairDone;

  /// No description provided for @arcaPairCancelled.
  ///
  /// In en, this message translates to:
  /// **'Pairing cancelled.'**
  String get arcaPairCancelled;

  /// No description provided for @arcaPairErrBusy.
  ///
  /// In en, this message translates to:
  /// **'Another pairing is already running on this device.'**
  String get arcaPairErrBusy;

  /// No description provided for @arcaPairErrNoSession.
  ///
  /// In en, this message translates to:
  /// **'No pairing is running.'**
  String get arcaPairErrNoSession;

  /// No description provided for @arcaPairErrInsecureUrl.
  ///
  /// In en, this message translates to:
  /// **'The hub address uses plain http. Use https, or a hub on this device.'**
  String get arcaPairErrInsecureUrl;

  /// No description provided for @arcaPairErrBadUrl.
  ///
  /// In en, this message translates to:
  /// **'The hub address is not valid.'**
  String get arcaPairErrBadUrl;

  /// No description provided for @arcaPairErrNotAvailable.
  ///
  /// In en, this message translates to:
  /// **'This hub does not offer arca pairing (it was not started with --arca).'**
  String get arcaPairErrNotAvailable;

  /// No description provided for @arcaPairErrUnauthorized.
  ///
  /// In en, this message translates to:
  /// **'The hub did not accept this device\'s token. Connect to the hub again.'**
  String get arcaPairErrUnauthorized;

  /// No description provided for @arcaPairErrForbidden.
  ///
  /// In en, this message translates to:
  /// **'This device is not approved on the hub yet. Approve it on the hub first.'**
  String get arcaPairErrForbidden;

  /// No description provided for @arcaPairErrConflict.
  ///
  /// In en, this message translates to:
  /// **'The offer changed on the hub. Start the pairing again.'**
  String get arcaPairErrConflict;

  /// No description provided for @arcaPairErrFingerprintMismatch.
  ///
  /// In en, this message translates to:
  /// **'That fingerprint does not match the key received. Nothing was saved. Start again and check the other device.'**
  String get arcaPairErrFingerprintMismatch;

  /// No description provided for @arcaPairErrAlreadyHasKey.
  ///
  /// In en, this message translates to:
  /// **'This device already has a vault key. Pairing is only for a new device.'**
  String get arcaPairErrAlreadyHasKey;

  /// No description provided for @arcaPairErrTimedOut.
  ///
  /// In en, this message translates to:
  /// **'No key arrived in time. Start the pairing again.'**
  String get arcaPairErrTimedOut;

  /// No description provided for @arcaPairErrStoreFailed.
  ///
  /// In en, this message translates to:
  /// **'The key could not be saved on this device.'**
  String get arcaPairErrStoreFailed;

  /// No description provided for @arcaPairErrHub.
  ///
  /// In en, this message translates to:
  /// **'Could not talk to the hub. Check the connection and try again.'**
  String get arcaPairErrHub;

  /// No description provided for @arcaPairErrNotInArcaMode.
  ///
  /// In en, this message translates to:
  /// **'Arca mode is not on on this device. Turn it on first.'**
  String get arcaPairErrNotInArcaMode;

  /// No description provided for @arcaPairErrNothingNewer.
  ///
  /// In en, this message translates to:
  /// **'No newer key is pending on this device, so there is nothing to replace. Nothing was changed.'**
  String get arcaPairErrNothingNewer;

  /// No description provided for @arcaPairErrNotNewer.
  ///
  /// In en, this message translates to:
  /// **'The key that arrived is not newer than this device\'s. Nothing was changed. Check that the other device really switched to a new key.'**
  String get arcaPairErrNotNewer;

  /// No description provided for @arcaPairErrHashMismatch.
  ///
  /// In en, this message translates to:
  /// **'The head code does not match any manifest the hub holds. Nothing was changed on this device. Check the code on the other device, and that it synced after switching. If both are right, do not trust this hub: it is not showing your vault.'**
  String get arcaPairErrHashMismatch;

  /// No description provided for @arcaSwapTitle.
  ///
  /// In en, this message translates to:
  /// **'Change the vault key'**
  String get arcaSwapTitle;

  /// No description provided for @arcaSwapGrantOpen.
  ///
  /// In en, this message translates to:
  /// **'Hand the new key to another device'**
  String get arcaSwapGrantOpen;

  /// No description provided for @arcaSwapReplaceOpen.
  ///
  /// In en, this message translates to:
  /// **'Replace this device\'s key with the newer one'**
  String get arcaSwapReplaceOpen;

  /// No description provided for @arcaSwapGrantIntro.
  ///
  /// In en, this message translates to:
  /// **'Hands this device\'s new vault key to a device that is still on the old key and is waiting for it. Pick that device, type the code it shows, then type the fingerprint and head code shown here on it.'**
  String get arcaSwapGrantIntro;

  /// No description provided for @arcaSwapReplaceIntro.
  ///
  /// In en, this message translates to:
  /// **'Replaces this device\'s old key with the newer one made on another device. You will read a code here and type it on the other device, then type the fingerprint and head code that device shows back here.'**
  String get arcaSwapReplaceIntro;

  /// No description provided for @arcaSwapAskFingerprint.
  ///
  /// In en, this message translates to:
  /// **'Now type the fingerprint and the head code the other device shows, in one line. Do not copy and paste: typing them is what protects you from a hub that shows a different vault.'**
  String get arcaSwapAskFingerprint;

  /// No description provided for @arcaSwapFingerprintLabel.
  ///
  /// In en, this message translates to:
  /// **'Fingerprint and head code'**
  String get arcaSwapFingerprintLabel;

  /// No description provided for @arcaSwapGranted.
  ///
  /// In en, this message translates to:
  /// **'Key sent. Now type this fingerprint and head code on the other device:'**
  String get arcaSwapGranted;

  /// No description provided for @arcaSwapDone.
  ///
  /// In en, this message translates to:
  /// **'Done: this device now uses the newer key. Sync to continue.'**
  String get arcaSwapDone;

  /// No description provided for @arcaSwapCancel.
  ///
  /// In en, this message translates to:
  /// **'Cancel the swap'**
  String get arcaSwapCancel;

  /// No description provided for @arcaSwapReplaceConfirmTitle.
  ///
  /// In en, this message translates to:
  /// **'Replace this device\'s key?'**
  String get arcaSwapReplaceConfirmTitle;

  /// No description provided for @arcaSwapReplaceConfirmBody.
  ///
  /// In en, this message translates to:
  /// **'This device drops its local sync copy and takes the newer key; the files of your vault stay. Do it only to follow a key change you made on another device, and have that device in front of you: you will type a fingerprint and a head code from it.'**
  String get arcaSwapReplaceConfirmBody;

  /// No description provided for @arcaSwapReplaceConfirmYes.
  ///
  /// In en, this message translates to:
  /// **'Replace the key'**
  String get arcaSwapReplaceConfirmYes;

  /// No description provided for @arcaSwapReplaceConfirmNo.
  ///
  /// In en, this message translates to:
  /// **'Not now'**
  String get arcaSwapReplaceConfirmNo;

  /// No description provided for @arcaSwapNothingPending.
  ///
  /// In en, this message translates to:
  /// **'No newer key is pending anymore. Nothing was changed.'**
  String get arcaSwapNothingPending;

  /// No description provided for @arcaPairErrSwapIncomplete.
  ///
  /// In en, this message translates to:
  /// **'The key swap did not finish. If it stopped half way, sync this device (Arca mode, Sync now) and start the swap again. If it fails the same way again, repeating will not fix it. If the cause is on this device (for example, no space left), remove it first. If it is the hub (it holds more than a swap can copy, or has damaged data), the swap cannot finish with the hub as it is: tell whoever runs it.'**
  String get arcaPairErrSwapIncomplete;

  /// No description provided for @arcaPairErrNoAcceptedHead.
  ///
  /// In en, this message translates to:
  /// **'This device has not accepted a manifest of its current key yet, so it has no head code to show. Sync this device first (Arca mode, Sync now), then try again.'**
  String get arcaPairErrNoAcceptedHead;

  /// No description provided for @arcaPairErrKeyOpensNothing.
  ///
  /// In en, this message translates to:
  /// **'This key does not open the vault the hub shows. Nothing was changed on this device. Check the other device, and do not trust this hub until you have.'**
  String get arcaPairErrKeyOpensNothing;

  /// No description provided for @arcaPairErrAnchorPending.
  ///
  /// In en, this message translates to:
  /// **'This device has not checked the version from its pairing yet. Sync this device first (Arca mode, Sync now), then hand the key over.'**
  String get arcaPairErrAnchorPending;

  /// No description provided for @arcaPairErrHistoryIncomplete.
  ///
  /// In en, this message translates to:
  /// **'This device's vault history is not whole, so it cannot show the version to check. Sync this device with the hub first; if it keeps happening, do not hand the key over from this device.'**
  String get arcaPairErrHistoryIncomplete;

  /// No description provided for @arcaPairErrHeadMismatch.
  ///
  /// In en, this message translates to:
  /// **'The head code does not match any version of this vault the hub holds. Nothing was saved. Check the text on the other device, and that it has synced; if both are right, do not trust this hub.'**
  String get arcaPairErrHeadMismatch;

  /// No description provided for @arcaPairErrNoneWithHistory.
  ///
  /// In en, this message translates to:
  /// **'The other device showed none, but the hub already holds versions of this vault. Sync the other device first, then pair this one again.'**
  String get arcaPairErrNoneWithHistory;

  /// No description provided for @arcaSwapErrNoOffers.
  ///
  /// In en, this message translates to:
  /// **'No device is waiting for a key. Start the swap on the device that is replacing its key first, then try again.'**
  String get arcaSwapErrNoOffers;

  /// No description provided for @arcaSwapBack.
  ///
  /// In en, this message translates to:
  /// **'Back to Arca mode'**
  String get arcaSwapBack;

  /// No description provided for @arcaModeOpen.
  ///
  /// In en, this message translates to:
  /// **'Arca mode'**
  String get arcaModeOpen;

  /// No description provided for @arcaModeTitle.
  ///
  /// In en, this message translates to:
  /// **'Arca mode'**
  String get arcaModeTitle;

  /// No description provided for @arcaModeIntro.
  ///
  /// In en, this message translates to:
  /// **'Syncs this device\'s vault with your other devices through the hub, encrypted on this device. It needs the vault key (pair this device first) and a hub started with --arca.'**
  String get arcaModeIntro;

  /// No description provided for @arcaModeNoHub.
  ///
  /// In en, this message translates to:
  /// **'Connect to a hub first (Connection screen), using a device the hub has already approved.'**
  String get arcaModeNoHub;

  /// No description provided for @arcaModeStatusOff.
  ///
  /// In en, this message translates to:
  /// **'Arca mode is off on this device.'**
  String get arcaModeStatusOff;

  /// No description provided for @arcaModeStatusOn.
  ///
  /// In en, this message translates to:
  /// **'Arca mode is on.'**
  String get arcaModeStatusOn;

  /// No description provided for @arcaModeEnable.
  ///
  /// In en, this message translates to:
  /// **'Turn on arca mode'**
  String get arcaModeEnable;

  /// No description provided for @arcaModeEnableTitle.
  ///
  /// In en, this message translates to:
  /// **'Turn on arca mode?'**
  String get arcaModeEnableTitle;

  /// No description provided for @arcaModeEnableWarning.
  ///
  /// In en, this message translates to:
  /// **'From now on this vault syncs through the arca. The older Send and Pull of this vault stop working on this device, and this version has no way to turn it off again. Turn it on only if your other devices use the arca mode too.'**
  String get arcaModeEnableWarning;

  /// No description provided for @arcaModeEnableYes.
  ///
  /// In en, this message translates to:
  /// **'Turn on'**
  String get arcaModeEnableYes;

  /// No description provided for @arcaModeEnableNo.
  ///
  /// In en, this message translates to:
  /// **'Not now'**
  String get arcaModeEnableNo;

  /// No description provided for @arcaModeSyncNow.
  ///
  /// In en, this message translates to:
  /// **'Sync now'**
  String get arcaModeSyncNow;

  /// No description provided for @arcaModeSyncing.
  ///
  /// In en, this message translates to:
  /// **'Syncing…'**
  String get arcaModeSyncing;

  /// No description provided for @arcaModeSynced.
  ///
  /// In en, this message translates to:
  /// **'{pulled, plural, =0{Synced. Nothing new from the hub.} one{Synced. 1 object received from the hub.} other{Synced. {pulled} objects received from the hub.}}'**
  String arcaModeSynced(int pulled);

  /// No description provided for @arcaModeVaultEmptied.
  ///
  /// In en, this message translates to:
  /// **'No file of the vault was accepted on this device (each one is gone or was left out), so nothing is syncing. This sync sent, received and removed nothing on your other devices.'**
  String get arcaModeVaultEmptied;

  /// No description provided for @arcaModeInsecureTitle.
  ///
  /// In en, this message translates to:
  /// **'This hub is not encrypted in transit'**
  String get arcaModeInsecureTitle;

  /// No description provided for @arcaModeInsecureWarning.
  ///
  /// In en, this message translates to:
  /// **'The hub at {address} uses http, which is not encrypted. This device\'s token will be sent without protection to that address, and anyone on the way could copy it (on the internet, that can be anyone). With it they could enter the hub as this device: use what the hub offers to approved devices, and read or delete what is stored there. The contents of your vault stay encrypted, but the token does not. If you can, use https. If you think the token leaked, revoke this device on the hub.'**
  String arcaModeInsecureWarning(String address);

  /// No description provided for @arcaModeInsecureYes.
  ///
  /// In en, this message translates to:
  /// **'I understand, sync anyway'**
  String get arcaModeInsecureYes;

  /// No description provided for @arcaModeInsecureNo.
  ///
  /// In en, this message translates to:
  /// **'Cancel'**
  String get arcaModeInsecureNo;

  /// No description provided for @arcaModeEpochsTitle.
  ///
  /// In en, this message translates to:
  /// **'A newer key is waiting'**
  String get arcaModeEpochsTitle;

  /// No description provided for @arcaModeEpochsIntro.
  ///
  /// In en, this message translates to:
  /// **'There is a notice of a newer key for this vault. Until you decide, this device keeps its old key and does not sync past it. If you created a new key on this phone and the change stopped half way, use “Resume a change that stopped half way” and do not acknowledge it. If it was on another device of yours or one you trust, use “Replace this device\'s key with the newer one”. If you do not recognise the change, check before you acknowledge it.'**
  String get arcaModeEpochsIntro;

  /// No description provided for @arcaModeEpochItem.
  ///
  /// In en, this message translates to:
  /// **'Key epoch {epoch}, manifest {id}'**
  String arcaModeEpochItem(int epoch, String id);

  /// No description provided for @arcaModeEpochsAcknowledge.
  ///
  /// In en, this message translates to:
  /// **'Acknowledge'**
  String get arcaModeEpochsAcknowledge;

  /// No description provided for @arcaModeEpochsAcknowledged.
  ///
  /// In en, this message translates to:
  /// **'{count, plural, one{1 newer key acknowledged.} other{{count} newer keys acknowledged.}}'**
  String arcaModeEpochsAcknowledged(int count);

  /// No description provided for @arcaModeEpochsChanged.
  ///
  /// In en, this message translates to:
  /// **'The list changed while you were looking. Nothing was acknowledged: check the keys below and try again.'**
  String get arcaModeEpochsChanged;

  /// No description provided for @arcaModeErrNotInArcaMode.
  ///
  /// In en, this message translates to:
  /// **'Arca mode is not on. Turn it on first.'**
  String get arcaModeErrNotInArcaMode;

  /// No description provided for @arcaModeErrAlreadyOn.
  ///
  /// In en, this message translates to:
  /// **'Arca mode is already on.'**
  String get arcaModeErrAlreadyOn;

  /// No description provided for @arcaModeErrNoKey.
  ///
  /// In en, this message translates to:
  /// **'This device has no vault key yet. Pair it with another device first.'**
  String get arcaModeErrNoKey;

  /// No description provided for @arcaModeErrSendPending.
  ///
  /// In en, this message translates to:
  /// **'A Send is waiting for a scan. Finish or cancel it, then try again.'**
  String get arcaModeErrSendPending;

  /// No description provided for @arcaModeErrInsecureUrl.
  ///
  /// In en, this message translates to:
  /// **'The hub address uses http and that is not accepted here. Use https.'**
  String get arcaModeErrInsecureUrl;

  /// No description provided for @arcaModeErrBadUrl.
  ///
  /// In en, this message translates to:
  /// **'The hub address is not valid.'**
  String get arcaModeErrBadUrl;

  /// No description provided for @arcaModeErrBadToken.
  ///
  /// In en, this message translates to:
  /// **'This device\'s token for the hub cannot be used. Connect to the hub again.'**
  String get arcaModeErrBadToken;

  /// No description provided for @arcaModeErrUnauthorized.
  ///
  /// In en, this message translates to:
  /// **'The hub does not recognize this device. Connect to the hub again, or approve this device on the hub.'**
  String get arcaModeErrUnauthorized;

  /// No description provided for @arcaModeErrOther.
  ///
  /// In en, this message translates to:
  /// **'Something went wrong. Check the connection and try again.'**
  String get arcaModeErrOther;

  /// No description provided for @arcaRotationOpen.
  ///
  /// In en, this message translates to:
  /// **'Lost a device? Change the key'**
  String get arcaRotationOpen;

  /// No description provided for @arcaRotationTitle.
  ///
  /// In en, this message translates to:
  /// **'Change the vault key'**
  String get arcaRotationTitle;

  /// No description provided for @arcaRotationIntro.
  ///
  /// In en, this message translates to:
  /// **'Use this when a device was lost or stolen. It makes a new vault key, and the lost device\'s copy of the vault stops being enough. First revoke the lost device\'s token on the hub.'**
  String get arcaRotationIntro;

  /// No description provided for @arcaRotationBegin.
  ///
  /// In en, this message translates to:
  /// **'Make the new key'**
  String get arcaRotationBegin;

  /// No description provided for @arcaRotationResumeOpen.
  ///
  /// In en, this message translates to:
  /// **'Resume a change that stopped half way'**
  String get arcaRotationResumeOpen;

  /// No description provided for @arcaRotationPhraseIntro.
  ///
  /// In en, this message translates to:
  /// **'These 24 words are the new key. Write them on paper, in order. They are shown only once and nobody can recover them for you.'**
  String get arcaRotationPhraseIntro;

  /// No description provided for @arcaRotationCaptureWarning.
  ///
  /// In en, this message translates to:
  /// **'Do not photograph this screen or take a screenshot: a copy of these words is a copy of your vault.'**
  String get arcaRotationCaptureWarning;

  /// No description provided for @arcaRotationTypeBack.
  ///
  /// In en, this message translates to:
  /// **'To show that you wrote them down, type these three words from the list:'**
  String get arcaRotationTypeBack;

  /// No description provided for @arcaRotationWordLabel.
  ///
  /// In en, this message translates to:
  /// **'Word {position}'**
  String arcaRotationWordLabel(int position);

  /// No description provided for @arcaRotationRevoked.
  ///
  /// In en, this message translates to:
  /// **'I already revoked the lost device\'s token on the hub.'**
  String get arcaRotationRevoked;

  /// No description provided for @arcaRotationConfirm.
  ///
  /// In en, this message translates to:
  /// **'Change the key'**
  String get arcaRotationConfirm;

  /// No description provided for @arcaRotationCancel.
  ///
  /// In en, this message translates to:
  /// **'Cancel'**
  String get arcaRotationCancel;

  /// No description provided for @arcaRotationConfirmTitle.
  ///
  /// In en, this message translates to:
  /// **'Change the vault key?'**
  String get arcaRotationConfirmTitle;

  /// No description provided for @arcaRotationConfirmBody.
  ///
  /// In en, this message translates to:
  /// **'The vault will switch to the new key and this cannot be undone. Your other devices will have to receive the new key before they can sync again.'**
  String get arcaRotationConfirmBody;

  /// No description provided for @arcaRotationConfirmNo.
  ///
  /// In en, this message translates to:
  /// **'Not now'**
  String get arcaRotationConfirmNo;

  /// No description provided for @arcaRotationConfirmYes.
  ///
  /// In en, this message translates to:
  /// **'Yes, change the key'**
  String get arcaRotationConfirmYes;

  /// No description provided for @arcaRotationResumeIntro.
  ///
  /// In en, this message translates to:
  /// **'Use this to finish a change that stopped half way. Type the same 24 words you wrote down, separated by spaces. Another key would not finish that change.'**
  String get arcaRotationResumeIntro;

  /// No description provided for @arcaRotationResumeLabel.
  ///
  /// In en, this message translates to:
  /// **'The 24 words'**
  String get arcaRotationResumeLabel;

  /// No description provided for @arcaRotationResumeConfirm.
  ///
  /// In en, this message translates to:
  /// **'Finish the change'**
  String get arcaRotationResumeConfirm;

  /// No description provided for @arcaRotationErrNotInArcaMode.
  ///
  /// In en, this message translates to:
  /// **'Arca mode is not on. Turn it on first.'**
  String get arcaRotationErrNotInArcaMode;

  /// No description provided for @arcaRotationErrNotDeclared.
  ///
  /// In en, this message translates to:
  /// **'You must confirm that the lost device\'s token was revoked on the hub. Nothing was changed.'**
  String get arcaRotationErrNotDeclared;

  /// No description provided for @arcaRotationErrWordMismatch.
  ///
  /// In en, this message translates to:
  /// **'One of the words did not match. Nothing was changed and that key was discarded: start again to get a new one.'**
  String get arcaRotationErrWordMismatch;

  /// No description provided for @arcaRotationErrBadPhrase.
  ///
  /// In en, this message translates to:
  /// **'Those words are not a valid key phrase. Check them against your paper and try again.'**
  String get arcaRotationErrBadPhrase;

  /// No description provided for @arcaRotationErrNoRotation.
  ///
  /// In en, this message translates to:
  /// **'There is no key waiting any more. Start again to get a new one.'**
  String get arcaRotationErrNoRotation;

  /// No description provided for @arcaRotationNotWrittenNew.
  ///
  /// In en, this message translates to:
  /// **'Nothing was written and that key was discarded.'**
  String get arcaRotationNotWrittenNew;

  /// No description provided for @arcaRotationNotWrittenResume.
  ///
  /// In en, this message translates to:
  /// **'Nothing was written by this attempt, but an earlier attempt may already have published this key: keep your 24 words.'**
  String get arcaRotationNotWrittenResume;

  /// No description provided for @arcaRotationCauseSameKey.
  ///
  /// In en, this message translates to:
  /// **'That key is the one the vault already uses. Start again to get a new key.'**
  String get arcaRotationCauseSameKey;

  /// No description provided for @arcaRotationCauseSameKeyResume.
  ///
  /// In en, this message translates to:
  /// **'That key is already the one the vault uses: if you were finishing a change, it is already done. If an earlier change stopped half way with ANOTHER phrase, type the 24 words of that one (a new key meets the epoch already published). If you were not finishing anything, start again to get a new key.'**
  String get arcaRotationCauseSameKeyResume;

  /// No description provided for @arcaRotationCauseBusy.
  ///
  /// In en, this message translates to:
  /// **'Another program is using the vault\'s folder or the sync state. Close it, wait a moment and try again.'**
  String get arcaRotationCauseBusy;

  /// No description provided for @arcaRotationCauseSyncFirst.
  ///
  /// In en, this message translates to:
  /// **'The copies of the vault do not agree yet, an interrupted update is waiting, or this device has not checked the version from its pairing yet. Sync first, then try again.'**
  String get arcaRotationCauseSyncFirst;

  /// No description provided for @arcaRotationCauseStorageChanged.
  ///
  /// In en, this message translates to:
  /// **'The storage no longer continues the history this device accepted (it went back in time, was replaced or was emptied). Check the hub or folder it syncs with, then try again. Do not delete the sync state files to get around it: that turns off the protection against the storage going back in time.'**
  String get arcaRotationCauseStorageChanged;

  /// No description provided for @arcaRotationCauseNeedsRepair.
  ///
  /// In en, this message translates to:
  /// **'Something this device needs cannot be used: the sync state is damaged, a stored manifest cannot be read, the logins folder is not usable, or there is no next key epoch. Changing the key will not fix it, and this screen cannot either. Do not delete the sync state files to get around it: that turns off the protection against the storage going back in time.'**
  String get arcaRotationCauseNeedsRepair;

  /// No description provided for @arcaRotationCauseNewerEpoch.
  ///
  /// In en, this message translates to:
  /// **'A newer key is already stored and this device has not accepted it. If a change of key on this device stopped half way with another phrase, use Resume a change that stopped half way, type the 24 words of that one and do not accept its epoch. If it was you or a device you trust that changed the key, use “Replace this device's key with the newer one” on this device, and on the device that changed the key choose “Hand the new key to another device”. If you do not recognise it, look at the pending key changes first and only then accept them: the epoch of a stored object is not authenticated, so anyone who holds the old key can forge one.'**
  String get arcaRotationCauseNewerEpoch;

  /// No description provided for @arcaRotationErrNewerEpochResume.
  ///
  /// In en, this message translates to:
  /// **'Nothing was written. These 24 words may not be the ones of the change that stopped half way (a forged object of a newer epoch causes the same error): check the pending key changes. If a change on this device did stop, type the 24 words of that change and do not accept its epoch. If it was you or a device you trust that changed the key, use “Replace this device's key with the newer one” on this device, and on the device that changed the key choose “Hand the new key to another device”. If you do not recognise it, look at the pending key changes first and only then accept them: the epoch of a stored object is not authenticated, so anyone who holds the old key can forge one.'**
  String get arcaRotationErrNewerEpochResume;

  /// No description provided for @arcaRotationErrNothingToResume.
  ///
  /// In en, this message translates to:
  /// **'Nothing was written, and no key change is waiting to be finished on this phone, so there is nothing to resume: these 24 words complete nothing here. If they are the key another of your devices already uses, keep them and use \"Replace this device\'s key with the newer one\", after looking at the pending key changes (the epoch of a stored object is not authenticated: if you do not recognise the change, do not accept it). To make a new key instead, go back and use \"Lost a device? Change the key\" (it is only shown while no newer key is pending).'**
  String get arcaRotationErrNothingToResume;

  /// No description provided for @arcaRotationErrNothingPublished.
  ///
  /// In en, this message translates to:
  /// **'No key was published, and that key was discarded. Start again to make a new key.'**
  String get arcaRotationErrNothingPublished;

  /// No description provided for @arcaRotationErrFailed.
  ///
  /// In en, this message translates to:
  /// **'The change stopped half way and may have been partly saved. Type the same 24 words to finish it. Do not make a new key.'**
  String get arcaRotationErrFailed;

  /// No description provided for @arcaRotationErrClassEmptied.
  ///
  /// In en, this message translates to:
  /// **'The change stopped half way: a class that the published change has is empty in the folder (it can be the logins, not only the vault). Put back ALL the files of that class that you did not mean to delete, only files that were there when the change started (for example from the trash), and NEVER an old backup as a whole: files you deleted on purpose would come back and be published to every device, credentials included. One file is only the minimum the program demands: the rest would be published as removed on every device. Then type the SAME 24 words again. If you emptied it on purpose: put any one file back, finish the change with the same 24 words, and only then delete it and sync. Another key would not finish it.'**
  String get arcaRotationErrClassEmptied;

  /// No description provided for @arcaRotationErrOther.
  ///
  /// In en, this message translates to:
  /// **'Something went wrong. Nothing was changed. Try again.'**
  String get arcaRotationErrOther;
}

class _AppLocalizationsDelegate
    extends LocalizationsDelegate<AppLocalizations> {
  const _AppLocalizationsDelegate();

  @override
  Future<AppLocalizations> load(Locale locale) {
    return SynchronousFuture<AppLocalizations>(lookupAppLocalizations(locale));
  }

  @override
  bool isSupported(Locale locale) =>
      <String>['en', 'pt'].contains(locale.languageCode);

  @override
  bool shouldReload(_AppLocalizationsDelegate old) => false;
}

AppLocalizations lookupAppLocalizations(Locale locale) {
  // Lookup logic when only language code is specified.
  switch (locale.languageCode) {
    case 'en':
      return AppLocalizationsEn();
    case 'pt':
      return AppLocalizationsPt();
  }

  throw FlutterError(
    'AppLocalizations.delegate failed to load unsupported locale "$locale". This is likely '
    'an issue with the localizations generation tool. Please file an issue '
    'on GitHub with a reproducible sample app and the gen-l10n configuration '
    'that was used.',
  );
}
