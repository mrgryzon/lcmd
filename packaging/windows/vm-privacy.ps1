<#
.SYNOPSIS
  VM-ONLY: turns off as much Windows tracking and telemetry as the documented
  settings allow on the Windows 11 test VM. Re-runnable; run it as
  Administrator. A CI runner does not need it.

.DESCRIPTION
  Uses only documented mechanisms: Group Policy registry values, services,
  scheduled tasks and the per-user privacy switches. It does not block
  Microsoft endpoints (no hosts-file or firewall rules), so winget, the Visual
  Studio installer, gvsbuild downloads, rustup and Windows Update keep working.
  Defender stays on (only cloud sample submission is off) and Windows Update
  is set to notify only, so nothing restarts the VM in the middle of a build.

  Per-user values are written for the Default profile (new users), every
  existing local profile and the current user.
#>
$ErrorActionPreference = 'Continue'
function Step($t) { Write-Host "==> $t" }
function Pol($path, $name, $value, $type = 'DWord') {
    if (-not (Test-Path $path)) { New-Item -Path $path -Force | Out-Null }
    try { New-ItemProperty -Path $path -Name $name -Value $value -PropertyType $type -Force -ErrorAction Stop | Out-Null }
    catch { Write-Warning "not set: $path $name ($($_.Exception.Message))" }   # a few keys are protected by Windows
}

Step 'Diagnostic data: minimum, no feedback, no error reporting'
$dc = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\DataCollection'
Pol $dc AllowTelemetry 0                      # Security level, honoured on Enterprise
Pol $dc DoNotShowFeedbackNotifications 1
Pol $dc LimitDiagnosticLogCollection 1
Pol $dc LimitDumpCollection 1
Pol $dc DisableOneSettingsDownloads 1
Pol $dc AllowDeviceNameInTelemetry 0
Pol 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\DataCollection' AllowTelemetry 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Error Reporting' Disabled 1
Pol 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting' Disabled 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\PCHealth\ErrorReporting' DoReport 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\TabletPC' PreventHandwritingDataSharing 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\HandwritingErrorReports' PreventHandwritingErrorReports 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\SQMClient\Windows' CEIPEnable 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\AppCompat' AITEnable 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\AppCompat' DisableInventory 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\AppCompat' DisableUAR 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\System' PublishUserActivities 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\System' UploadUserActivities 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\System' EnableActivityFeed 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\System' AllowCrossDeviceClipboard 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\System' EnableCdp 0

Step 'Services: DiagTrack and dmwappushservice off'
foreach ($s in 'DiagTrack', 'dmwappushservice') {
    if (Get-Service $s -ErrorAction SilentlyContinue) {
        Stop-Service $s -Force -ErrorAction SilentlyContinue
        Set-Service $s -StartupType Disabled
    }
}

Step 'Scheduled tasks: CEIP, Compatibility Appraiser, feedback, telemetry'
$tasks = @(
    '\Microsoft\Windows\Customer Experience Improvement Program\*',
    '\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser*',
    '\Microsoft\Windows\Application Experience\ProgramDataUpdater',
    '\Microsoft\Windows\Application Experience\StartupAppTask',
    '\Microsoft\Windows\Application Experience\PcaPatchDbTask',
    '\Microsoft\Windows\Application Experience\MareBackup',
    '\Microsoft\Windows\Feedback\Siuf\*',
    '\Microsoft\Windows\Autochk\Proxy',
    '\Microsoft\Windows\DiskDiagnostic\Microsoft-Windows-DiskDiagnosticDataCollector',
    '\Microsoft\Windows\Windows Error Reporting\QueueReporting',
    '\Microsoft\Windows\Device Information\Device*',
    '\Microsoft\Windows\Flighting\*',
    '\Microsoft\Windows\NetTrace\GatherNetworkInfo',
    '\Microsoft\Windows\Maps\MapsToastTask',
    '\Microsoft\Windows\Maps\MapsUpdateTask')
foreach ($t in $tasks) {
    $dir = (Split-Path $t -Parent) + '\'
    $leaf = Split-Path $t -Leaf
    Get-ScheduledTask -TaskPath $dir -TaskName $leaf -ErrorAction SilentlyContinue |
        Where-Object State -ne 'Disabled' |
        ForEach-Object { Disable-ScheduledTask -TaskPath $_.TaskPath -TaskName $_.TaskName -ErrorAction SilentlyContinue | Out-Null }
}

Step 'Advertising ID, location, speech, inking, Cortana, Copilot, Recall, web search, consumer features'
$cc = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\CloudContent'
Pol $cc DisableWindowsConsumerFeatures 1
Pol $cc DisableSoftLanding 1
Pol $cc DisableWindowsSpotlightFeatures 1
Pol $cc DisableTailoredExperiencesWithDiagnosticData 1
Pol $cc DisableCloudOptimizedContent 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\AdvertisingInfo' DisabledByGroupPolicy 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\LocationAndSensors' DisableLocation 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\LocationAndSensors' DisableWindowsLocationProvider 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\LocationAndSensors' DisableSensors 1
Pol 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\location' Value 'Deny' String
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\InputPersonalization' AllowInputPersonalization 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\InputPersonalization' RestrictImplicitInkCollection 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\InputPersonalization' RestrictImplicitTextCollection 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\InputPersonalization' AllowInputPersonalization 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\InputPersonalization' AllowInputPersonalization 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Search' AllowCortana 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Search' AllowCortanaAboveLock 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Search' AllowSearchToUseLocation 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Search' ConnectedSearchUseWeb 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Search' DisableWebSearch 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Explorer' DisableSearchBoxSuggestions 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot' TurnOffWindowsCopilot 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsAI' DisableAIDataAnalysis 1      # Recall snapshots
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsAI' AllowRecallEnablement 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Windows Feeds' EnableFeeds 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Dsh' AllowNewsAndInterests 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OneDrive' DisableFileSyncNGSC 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Personalization' NoLockScreenCamera 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows NT\CurrentVersion\Software Protection Platform' NoGenTicket 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\System' EnableSmartScreen 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OOBE' DisablePrivacyExperience 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\AppPrivacy' LetAppsAccessLocation 2
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\AppPrivacy' LetAppsGetDiagnosticInfo 2
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Speech' AllowSpeechModelUpdate 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Messaging' AllowMessageSync 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\NetworkConnectivityStatusIndicator' NoActiveProbe 0   # keep the network indicator working
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\DeliveryOptimization' DODownloadMode 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\FindMyDevice' AllowFindMyDevice 0
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\MRT' DontReportInfectionInformation 1

Step 'Defender stays on; cloud sample submission and SmartScreen reputation off'
$sp = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows Defender\Spynet'
Pol $sp SpynetReporting 0
Pol $sp SubmitSamplesConsent 2        # never send samples
Pol $sp DisableBlockAtFirstSeen 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows Defender\Reporting' DisableGenericRePorts 1
try { Set-MpPreference -MAPSReporting Disabled -SubmitSamplesConsent NeverSend -ErrorAction Stop } catch { Write-Warning $_ }
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\System' EnableSmartScreen 0
Pol 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer' SmartScreenEnabled 'Off' String
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\MicrosoftEdge\PhishingFilter' EnabledV9 0

Step 'Windows Update: notify only (it still works, but never installs or restarts by itself)'
$au = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU'
Pol $au NoAutoUpdate 0
Pol $au AUOptions 2
Pol $au NoAutoRebootWithLoggedOnUsers 1
Pol 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate' SetAutoRestartNotificationDisable 1

Step 'Microsoft Edge policies'
$ed = 'HKLM:\SOFTWARE\Policies\Microsoft\Edge'
Pol $ed MetricsReportingEnabled 0
Pol $ed DiagnosticData 0
Pol $ed SendSiteInfoToImproveServices 0
Pol $ed UserFeedbackAllowed 0
Pol $ed PersonalizationReportingEnabled 0
Pol $ed SpotlightExperiencesAndRecommendationsEnabled 0
Pol $ed EdgeShoppingAssistantEnabled 0
Pol $ed ShowRecommendationsEnabled 0
Pol $ed SearchSuggestEnabled 0
Pol $ed ResolveNavigationErrorsUseWebService 0
Pol $ed AlternateErrorPagesEnabled 0
Pol $ed SyncDisabled 1
Pol $ed BrowserSignin 0
Pol $ed HubsSidebarEnabled 0
Pol $ed CopilotPageContext 0
Pol $ed HideFirstRunExperience 1
Pol $ed StartupBoostEnabled 0
Pol $ed BackgroundModeEnabled 0
Pol $ed SmartScreenEnabled 0
Pol $ed PromotionalTabsEnabled 0

Step 'Per-user switches (Default profile, existing profiles, current user)'
function Set-UserPrivacy($root) {
    function U($sub, $name, $value, $type = 'DWord') { Pol "$root\$sub" $name $value $type }
    U 'Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo' Enabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\Privacy' TailoredExperiencesWithDiagnosticDataEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager' ContentDeliveryAllowed 0
    U 'Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager' OemPreInstalledAppsEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager' PreInstalledAppsEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager' PreInstalledAppsEverEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager' SilentInstalledAppsEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager' SoftLandingEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager' SystemPaneSuggestionsEnabled 0
    foreach ($n in 'SubscribedContent-310093Enabled', 'SubscribedContent-338387Enabled', 'SubscribedContent-338388Enabled',
                   'SubscribedContent-338389Enabled', 'SubscribedContent-338393Enabled', 'SubscribedContent-353694Enabled',
                   'SubscribedContent-353696Enabled', 'SubscribedContent-353698Enabled', 'SubscribedContent-88000326Enabled',
                   'RotatingLockScreenEnabled', 'RotatingLockScreenOverlayEnabled', 'SubscribedContentEnabled', 'FeatureManagementEnabled') {
        U 'Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager' $n 0
    }
    U 'Software\Microsoft\Windows\CurrentVersion\SystemSettings\AccountNotifications' EnableAccountNotifications 0
    U 'Software\Microsoft\Windows\CurrentVersion\UserProfileEngagement' ScoobeSystemSettingEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\Search' BingSearchEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\Search' CortanaConsent 0
    U 'Software\Microsoft\Windows\CurrentVersion\Search' SearchboxTaskbarMode 1
    U 'Software\Microsoft\Windows\CurrentVersion\SearchSettings' IsDynamicSearchBoxEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\SearchSettings' IsAADCloudSearchEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\SearchSettings' IsMSACloudSearchEnabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\SearchSettings' SafeSearchMode 0
    U 'Software\Policies\Microsoft\Windows\Explorer' DisableSearchBoxSuggestions 1
    U 'Software\Policies\Microsoft\Windows\WindowsCopilot' TurnOffWindowsCopilot 1
    U 'Software\Policies\Microsoft\Windows\WindowsAI' DisableAIDataAnalysis 1
    U 'Software\Policies\Microsoft\Windows\CloudContent' DisableWindowsSpotlightFeatures 1
    U 'Software\Policies\Microsoft\Windows\CloudContent' DisableTailoredExperiencesWithDiagnosticData 1
    U 'Software\Microsoft\Siuf\Rules' NumberOfSIUFInPeriod 0                      # feedback frequency: never
    U 'Software\Microsoft\Siuf\Rules' PeriodInNanoSeconds 0 'QWord'
    U 'Software\Microsoft\InputPersonalization' RestrictImplicitInkCollection 1
    U 'Software\Microsoft\InputPersonalization' RestrictImplicitTextCollection 1
    U 'Software\Microsoft\InputPersonalization\TrainedDataStore' HarvestContacts 0
    U 'Software\Microsoft\Personalization\Settings' AcceptedPrivacyPolicy 0
    U 'Software\Microsoft\Windows\CurrentVersion\Privacy' TailoredExperiencesWithDiagnosticDataEnabled 0
    U 'Software\Microsoft\Speech_OneCore\Settings\OnlineSpeechPrivacy' HasAccepted 0
    U 'Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\location' Value 'Deny' 'String'
    U 'Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\userAccountInformation' Value 'Deny' 'String'
    U 'Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\appDiagnostics' Value 'Deny' 'String'
    U 'Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced' Start_TrackProgs 0
    U 'Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced' ShowSyncProviderNotifications 0
    U 'Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced' Start_IrisRecommendations 0
    U 'Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced' TaskbarDa 0
    U 'Software\Microsoft\Windows\CurrentVersion\Explorer' ShowFrequent 0
    U 'Software\Microsoft\Windows\CurrentVersion\Explorer' ShowRecent 0
    U 'Software\Microsoft\Windows\CurrentVersion\Explorer' ShowCloudFilesInQuickAccess 0
    U 'Software\Microsoft\Windows\CurrentVersion\Notifications\Settings' NOC_GLOBAL_SETTING_ALLOW_TOASTS_ABOVE_LOCK 0
    U 'Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\Windows.SystemToast.Suggested' Enabled 0
    U 'Software\Microsoft\Windows\CurrentVersion\PushNotifications' ToastEnabled 0
    U 'Software\Microsoft\Edge\Main' HideFirstRunExperience 1 # harmless when Edge reads policy instead
    U 'Software\Policies\Microsoft\Windows\DataCollection' AllowTelemetry 0
}
$targets = @()
$defaultHive = 'C:\Users\Default\NTUSER.DAT'
$loaded = @()
if (Test-Path $defaultHive) {
    & reg.exe load HKU\LcmdDefault $defaultHive | Out-Null
    if ($LASTEXITCODE -eq 0) { $loaded += 'HKU\LcmdDefault'; $targets += 'Registry::HKEY_USERS\LcmdDefault' }
}
foreach ($p in Get-ChildItem 'C:\Users' -Directory -ErrorAction SilentlyContinue) {
    if ($p.Name -in 'Default', 'Public', 'All Users', 'Default User') { continue }
    $hive = Join-Path $p.FullName 'NTUSER.DAT'
    if (-not (Test-Path $hive)) { continue }
    $sid = try { (New-Object Security.Principal.NTAccount($p.Name)).Translate([Security.Principal.SecurityIdentifier]).Value } catch { $null }
    if ($sid -and (Test-Path "Registry::HKEY_USERS\$sid")) {
        $targets += "Registry::HKEY_USERS\$sid"          # already loaded (logged on)
    } else {
        $name = 'LcmdUser_' + $p.Name
        & reg.exe load "HKU\$name" $hive | Out-Null
        if ($LASTEXITCODE -eq 0) { $loaded += "HKU\$name"; $targets += "Registry::HKEY_USERS\$name" }
    }
}
foreach ($t in $targets) { Set-UserPrivacy $t }
[gc]::Collect(); [gc]::WaitForPendingFinalizers()
foreach ($h in $loaded) { & reg.exe unload $h | Out-Null }

Step 'Done. Verify with: Get-Service DiagTrack; (Get-ItemProperty HKLM:\SOFTWARE\Policies\Microsoft\Windows\DataCollection).AllowTelemetry'
