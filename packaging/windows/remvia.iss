; Windows-Installer für Remvia (Inno Setup 6).
;
;   iscc /DVersion=0.2.0 /DBinDir=<ordner-mit-exes> /O<ausgabe> packaging\windows\remvia.iss
;
; Installiert ohne Administratorrechte nach %LOCALAPPDATA%\Programs\Remvia
; (wahlweise für alle Benutzer nach „Programme“), legt Startmenü-Eintrag und
; Autostart an und beendet vor Updates und Deinstallation laufende Instanzen.
;
; Installation für alle Benutzer: Remvia läuft als Windows-Dienst
; (`remvia-agent.exe service install`) und ist damit auch am Sperr- und
; Anmeldebildschirm erreichbar; kein Autostart-Eintrag. Die Richtlinie
; SoftwareSASGeneration erlaubt dem Dienst, Strg+Alt+Entf auszulösen.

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
de.ServiceInstall=Dienst wird eingerichtet …
en.ServiceInstall=Setting up the service …
de.ServiceFailed=Der Dienst „Remvia“ konnte nicht eingerichtet werden (Fehlercode %1). Details: remvia-agent.exe service install in einer Administrator-Konsole ausführen.
en.ServiceFailed=The "Remvia" service could not be set up (error code %1). For details run remvia-agent.exe service install in an administrator console.

[Tasks]
; Für alle Benutzer startet der Dienst Remvia, ein Autostart ist unnötig.
Name: "autostart"; Description: "{cm:Autostart}"; Check: not IsAdminInstallMode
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
; Für alle Benutzer: Autostart des installierenden Benutzers aus einer früheren
; Installation nur für ihn entfernen, sonst startet dort ein zweiter Agent.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "Remvia"; Flags: deletevalue; Check: IsAdminInstallMode
; Dienst darf Strg+Alt+Entf auslösen (vorhandene Einstellungen bleiben, siehe SasPolicyValue).
Root: HKLM; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System"; ValueType: dword; ValueName: "SoftwareSASGeneration"; ValueData: "{code:SasPolicyValue}"; Check: IsAdminInstallMode

[Run]
; Für alle Benutzer richtet CurStepChanged den Dienst ein (mit Fehlerprüfung).
Filename: "{app}\remvia-agent.exe"; Description: "{cm:LaunchProgram,Remvia}"; Flags: nowait postinstall skipifsilent; Check: not IsAdminInstallMode
; Self-Update aus Remvia (still, mit /restart=1): danach wieder starten.
Filename: "{app}\remvia-agent.exe"; Flags: nowait runasoriginaluser; Check: RestartAfterUpdate

[UninstallDelete]
; Konfiguration des Dienstes (Geräteschlüssel, Kennwort-Prüfwert) und Logs.
Type: filesandordirs; Name: "{commonappdata}\Remvia"; Check: IsAdminInstallMode

[UninstallRun]
Filename: "{app}\remvia-agent.exe"; Parameters: "service uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveService"; Check: IsAdminInstallMode
Filename: "{sys}\taskkill.exe"; Parameters: "/F /T /IM remvia-agent.exe /IM remvia-ui.exe"; Flags: runhidden; RunOnceId: "StopRemvia"

[Code]
const
  PolicyKey = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System';

function RestartAfterUpdate: Boolean;
begin
  // Der Dienst startet nach „service install“ von selbst.
  Result := WizardSilent and (ExpandConstant('{param:restart|0}') = '1') and not IsAdminInstallMode;
end;

// SoftwareSASGeneration: Bit 1 = Dienste dürfen SendSAS aufrufen. Andere
// Bits (z. B. Erleichterte Bedienung) bleiben erhalten.
function SasPolicyValue(Param: String): String;
var
  Value: Cardinal;
begin
  if not RegQueryDWordValue(HKLM, PolicyKey, 'SoftwareSASGeneration', Value) then
    Value := 0;
  Result := IntToStr(Value or 1);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
begin
  if (CurStep = ssPostInstall) and IsAdminInstallMode then
  begin
    WizardForm.StatusLabel.Caption := CustomMessage('ServiceInstall');
    if not Exec(ExpandConstant('{app}\remvia-agent.exe'), 'service install', '', SW_HIDE,
      ewWaitUntilTerminated, Code) or (Code <> 0) then
      SuppressibleMsgBox(FmtMessage(CustomMessage('ServiceFailed'), [IntToStr(Code)]),
        mbError, MB_OK, IDOK);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  // Dienst sauber stoppen (net stop wartet darauf), dann übrige Prozesse
  // (Helfer, Fenster, Agents der Benutzer) beenden.
  if IsAdminInstallMode then
    Exec(ExpandConstant('{sys}\net.exe'), 'stop Remvia', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM remvia-agent.exe /IM remvia-ui.exe',
    '', SW_HIDE, ewWaitUntilTerminated, Code);
  Result := '';
end;
