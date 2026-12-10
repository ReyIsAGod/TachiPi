; TachiPi — Inno Setup script (Windows x64).
; Built in CI with ISCC; injected with /DAppVersion and /DVersionSuffix.
[Setup]
AppName=TachiPi
AppVersion={#AppVersion}
AppPublisher=TachiPi
AppPublisherURL=https://github.com/ReyIsAGod/TachiPi
DefaultDirName={localappdata}\Programs\TachiPi
DefaultGroupName=TachiPi
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputBaseFilename=TachiPi-{#AppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName=TachiPi

[Files]
; Inno resolves Source paths relative to this script (packaging\windows\), so
; the CI staging folder is two levels up: <repo>\dist\stage.
Source: "..\..\dist\stage\TachiPi.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\dist\stage\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Dirs]
Name: "{localappdata}\TachiPi"

[Icons]
Name: "{group}\TachiPi"; Filename: "{app}\TachiPi.exe"
Name: "{autodesktop}\TachiPi"; Filename: "{app}\TachiPi.exe"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked
Name: "suwayomi"; Description: "Set up Suwayomi-Server on first launch (downloads ~330 MB with its Java runtime; enables Tachiyomi extensions)"; GroupDescription: "Extension server (optional):"; Flags: unchecked

[UninstallDelete]
; User data (library, downloads folder choice) lives outside the install dir and is kept.
Type: files; Name: "{localappdata}\TachiPi\setup-suwayomi.flag"

[Run]
Filename: "{app}\TachiPi.exe"; Description: "Launch TachiPi"; Flags: nowait postinstall skipifsilent

[Code]
procedure CurStepChanged(CurStep: TSetupStep);
var
  FlagPath: String;
  Key: String;
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('suwayomi') then begin
    FlagPath := ExpandConstant('{localappdata}\TachiPi\setup-suwayomi.flag');
    ForceDirectories(ExtractFileDir(FlagPath));
    Key := 'windows:' + '{#AppVersion}' + ':' + IntToStr(GetTickCount64);
    SaveStringToFile(FlagPath, Key, False);
  end;
end;
