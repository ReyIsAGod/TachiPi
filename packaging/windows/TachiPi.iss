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
; ISCC resolves OutputDir relative to this script; ..\..\ is the repo root,
; where the workflow's upload-artifact patterns look for the setup exe.
OutputDir=..\..
SetupIconFile=..\..\src-tauri\icons\icon.ico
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
Name: "{group}\TachiPi"; Filename: "{app}\TachiPi.exe"; Tasks: startmenuicon
Name: "{autodesktop}\TachiPi"; Filename: "{app}\TachiPi.exe"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked
Name: "startmenuicon"; Description: "Create a Start menu shortcut"; GroupDescription: "Shortcuts:"
Name: "suwayomi"; Description: "Set up Suwayomi-Server on first launch (downloads Suwayomi-Server with its Java runtime on first launch; enables Tachiyomi extensions)"; GroupDescription: "Extension server (optional):"; Flags: unchecked
Name: "syncthing"; Description: "Enable built-in device sync on first launch (downloads the Syncthing engine on first launch; syncs the downloads folder with Android)"; GroupDescription: "Sync (optional):"; Flags: unchecked

[UninstallDelete]
; User data (library, downloads folder choice) lives outside the install dir and is kept.
Type: files; Name: "{localappdata}\TachiPi\setup-suwayomi.flag"
Type: files; Name: "{localappdata}\TachiPi\setup-syncthing.flag"

[Run]
; No skipifsilent: the in-app updater runs this setup /VERYSILENT, and the
; postinstall launch is what restarts TachiPi on the new version once the
; installer finishes (the running app is closed via Restart Manager).
Filename: "{app}\TachiPi.exe"; Description: "Launch TachiPi"; Flags: nowait postinstall

[Code]
// GetTickCount64 is a WinAPI function, not a Pascal Script built-in (calling it
// bare fails ISCC with "Unknown identifier"), so declare it external.
function GetTickCount64: Int64; external 'GetTickCount64@kernel32.dll stdcall';

procedure CurStepChanged(CurStep: TSetupStep);
var
  FlagPath: String;
  Key: String;
begin
  if CurStep = ssPostInstall then begin
    if WizardIsTaskSelected('suwayomi') then begin
      FlagPath := ExpandConstant('{localappdata}\TachiPi\setup-suwayomi.flag');
      ForceDirectories(ExtractFileDir(FlagPath));
      Key := 'windows:' + '{#AppVersion}' + ':' + IntToStr(GetTickCount64);
      SaveStringToFile(FlagPath, Key, False);
    end;
    if WizardIsTaskSelected('syncthing') then begin
      FlagPath := ExpandConstant('{localappdata}\TachiPi\setup-syncthing.flag');
      ForceDirectories(ExtractFileDir(FlagPath));
      Key := 'windows:' + '{#AppVersion}' + ':' + IntToStr(GetTickCount64);
      SaveStringToFile(FlagPath, Key, False);
    end;
  end;
end;
