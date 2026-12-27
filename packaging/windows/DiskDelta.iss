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

[Code]
procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
begin
  if CurStep = ssPostInstall then begin
    if (not Exec(ExpandConstant('{app}\diskdelta.exe'), 'security --initialize',
                 ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, Code)) or (Code <> 0) then begin
      Log('DiskDelta security check failed. No existing permissions were relaxed.');
      SuppressibleMsgBox('系统目录或采集器未通过权限检查。请在“计划与诊断”中查看原因。已有配置和权限保持原样。',
                         mbError, MB_OK, IDOK);
    end;
  end;
end;
