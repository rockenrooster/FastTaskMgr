; FastTaskMgr Rust. It installs beside the .NET FastTaskMgr instead of over it: its own AppId,
; folder, executable name, Start menu entry and App Paths key.
#define AppName "FastTaskMgr Rust"
#define ExeName "FastTaskMgrRust.exe"
#ifndef AppVersion
#define AppVersion "0.0.0.0"
#endif
#ifndef SourceDir
#define SourceDir "..\rust\target\publish"
#endif
#ifndef OutputDir
#define OutputDir "..\artifacts"
#endif

[Setup]
AppId={{56984812-0794-4F57-8FC4-0393FC007D5A}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=FastTaskMgr
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
OutputDir={#OutputDir}
OutputBaseFilename=FastTaskMgrRust-Setup
SetupIconFile=..\rust\crates\ftm-app\assets\FastTaskMgr.ico
UninstallDisplayIcon={app}\{#ExeName}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
#if Ver >= EncodeVer(6, 3, 0)
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
#else
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
#endif
CloseApplications=yes
CloseApplicationsFilter={#ExeName}
RestartApplications=no
VersionInfoVersion={#AppVersion}
VersionInfoCompany=FastTaskMgr
VersionInfoDescription={#AppName} Setup
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional icons:"; Flags: checkedonce

[Files]
Source: "{#SourceDir}\{#ExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#ExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#ExeName}"; Tasks: desktopicon

[Registry]
Root: HKLM; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{#ExeName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#ExeName}"; Flags: uninsdeletekey
Root: HKLM; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{#ExeName}"; ValueType: string; ValueName: "Path"; ValueData: "{app}"; Flags: uninsdeletekey

[Run]
Filename: "{app}\{#ExeName}"; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\{#ExeName}"; Flags: nowait skipifnotsilent

[UninstallRun]
; If Task Manager shortcuts open this copy, hand them back to Windows before the program is
; deleted; otherwise Ctrl+Shift+Esc would point at a missing file.
Filename: "{app}\{#ExeName}"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "ReleaseTaskManager"
