[Setup]
AppId=local.diskdelta
AppName=DiskDelta
AppVersion={#DiskDeltaVersion}
VersionInfoVersion={#DiskDeltaVersion}.0
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
DefaultDirName={autopf}\DiskDelta
DisableDirPage=yes
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\diskdelta-gui.exe
RestartApplications=no
WizardStyle=modern
InfoAfterFile=INSTALL.txt
OutputDir=..\..\dist
OutputBaseFilename=DiskDelta-{#DiskDeltaVersion}-windows-x86_64-setup
Compression=lzma2
SolidCompression=yes

[Files]
Source: "..\..\target\release\diskdelta.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\diskdelta-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\smartctl\windows\smartctl.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\smartctl\windows\smartmontools\*"; DestDir: "{app}\smartmontools"; Flags: ignoreversion recursesubdirs
Source: "..\..\config.example.toml"; DestDir: "{app}"; Flags: ignoreversion
Source: "INSTALL.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\DiskDelta"; Filename: "{app}\diskdelta-gui.exe"; WorkingDir: "{app}"
