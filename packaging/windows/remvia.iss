; Windows-Installer für Remvia (Inno Setup 6).
;
;   iscc /DVersion=0.2.0 /DBinDir=<ordner-mit-exes> /O<ausgabe> packaging\windows\remvia.iss
;
; Installiert ohne Administratorrechte nach %LOCALAPPDATA%\Programs\Remvia
; (wahlweise für alle Benutzer nach „Programme“), legt Startmenü-Eintrag und
; Autostart an und beendet vor Updates und Deinstallation laufende Instanzen.

#ifndef Version
  #define Version "0.0.0"
#endif
#ifndef BinDir
  #define BinDir "..\..\target\release"
#endif

[Setup]
AppId={{8F94B779-73DC-49EB-A89D-5BD696BEC9FB}
AppName=Remvia
AppVersion={#Version}
AppVerName=Remvia {#Version}
AppPublisher=Remvia
AppPublisherURL=https://github.com/Man-in-Black/remvia
AppSupportURL=https://github.com/Man-in-Black/remvia/issues
VersionInfoVersion={#Version}
DefaultDirName={autopf}\Remvia
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputBaseFilename=remvia-windows-x64-setup
SetupIconFile=remvia.ico
UninstallDisplayIcon={app}\remvia.ico
UninstallDisplayName=Remvia
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
; Laufende Instanzen beendet PrepareToInstall selbst (der Agent hat kein
; Fenster, das der Restart Manager höflich schließen könnte).
CloseApplications=no

[Languages]
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
de.Autostart=Remvia bei der Anmeldung starten
en.Autostart=Start Remvia when signing in

[Tasks]
Name: "autostart"; Description: "{cm:Autostart}"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#BinDir}\remvia-agent.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\remvia-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "remvia.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Remvia"; Filename: "{app}\remvia-agent.exe"; IconFilename: "{app}\remvia.ico"
Name: "{autodesktop}\Remvia"; Filename: "{app}\remvia-agent.exe"; IconFilename: "{app}\remvia.ico"; Tasks: desktopicon

[Registry]
; HKA = HKCU bei Installation für den eigenen Benutzer, sonst HKLM.
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Remvia"; ValueData: """{app}\remvia-agent.exe"""; Flags: uninsdeletevalue; Tasks: autostart
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "Remvia"; Flags: deletevalue; Tasks: not autostart

[Run]
Filename: "{app}\remvia-agent.exe"; Description: "{cm:LaunchProgram,Remvia}"; Flags: nowait postinstall skipifsilent
; Self-Update aus Remvia (still, mit /restart=1): danach wieder starten.
Filename: "{app}\remvia-agent.exe"; Flags: nowait runasoriginaluser; Check: RestartAfterUpdate

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /T /IM remvia-agent.exe /IM remvia-ui.exe"; Flags: runhidden; RunOnceId: "StopRemvia"

[Code]
function RestartAfterUpdate: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:restart|0}') = '1');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM remvia-agent.exe /IM remvia-ui.exe',
    '', SW_HIDE, ewWaitUntilTerminated, Code);
  Result := '';
end;
