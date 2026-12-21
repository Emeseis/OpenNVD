#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif

#ifndef MyStageDir
  #define MyStageDir "..\..\dist\windows-stage"
#endif

#ifndef MyOutputDir
  #define MyOutputDir "..\..\dist"
#endif

[Setup]
AppId={{8F3B9C1E-4D7A-4E2F-9B61-5C8A1D2E3F40}
AppName=OpenNVD
AppVersion={#MyAppVersion}
AppVerName=OpenNVD {#MyAppVersion}
AppPublisher=OpenNVD
AppPublisherURL=https://github.com/Emeseis/OpenNVD
AppSupportURL=https://github.com/Emeseis/OpenNVD/issues
AppUpdatesURL=https://github.com/Emeseis/OpenNVD/releases
DefaultDirName={autopf}\OpenNVD
DefaultGroupName=OpenNVD
AllowNoIcons=yes
LicenseFile=..\..\LICENSE
OutputDir={#MyOutputDir}
OutputBaseFilename=OpenNVD-{#MyAppVersion}-windows-x86_64-setup
SetupIconFile=..\..\assets\opennvd.ico
UninstallDisplayIcon={app}\opennvd.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "brazilianportuguese"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#MyStageDir}\opennvd.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyStageDir}\libmpv-2.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyStageDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MyStageDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\OpenNVD"; Filename: "{app}\opennvd.exe"
Name: "{autodesktop}\OpenNVD"; Filename: "{app}\opennvd.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\opennvd.exe"; Description: "{cm:LaunchProgram,OpenNVD}"; Flags: nowait postinstall skipifsilent
