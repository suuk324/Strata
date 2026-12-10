; Strata Remote (Strata 远程) v5.1.1 Windows Installer Script (Inno Setup 6)
; Bundles lumadesk-host.exe + lumadesk-svc.exe, configures Single-UDP Firewall (47990/47988/5353),
; optional auto-start & optional SYSTEM Service for UAC/Lock-Screen control.

#define MyAppName "Strata Remote"
#define MyAppVersion "5.1.1"
#define MyAppPublisher "Strata Remote"
#define MyAppExeName "lumadesk-host.exe"

[Setup]
AppId={{7B61D2F8-44C2-4D9E-9A55-938025E12E01}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\Strata Remote
DefaultGroupName={#MyAppName}
AllowNoIcons=yes
OutputDir=..\dist
OutputBaseFilename=StrataRemote-Setup-5.1.1-x64
SetupIconFile=..\host-windows\crates\lumadesk-host\assets\strata.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "快捷方式:"
Name: "autostart"; Description: "开机自动启动 Strata Remote"; GroupDescription: "后台服务:"
Name: "installsvc"; Description: "安装系统后台服务（支持远程锁屏登录、Ctrl+Alt+Del 与 UAC 弹窗操作）"; GroupDescription: "后台服务:"; Flags: unchecked

[Files]
Source: "..\host-windows\target\release\lumadesk-host.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\host-windows\target\release\lumadesk-svc.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.zh-CN.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Strata"; ValueData: """{app}\{#MyAppExeName}"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
; Clean up legacy rule and apply Single-UDP Firewall Rule (zero TCP ports needed!)
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""LumaDesk UDP"""; Flags: runhidden
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""Strata Remote UDP"""; Flags: runhidden
Filename: "netsh"; Parameters: "advfirewall firewall add rule name=""Strata Remote UDP"" dir=in action=allow protocol=UDP localport=5353,47988,47990 program=""{app}\{#MyAppExeName}"" profile=any"; Flags: runhidden
; Optional Session 0 SYSTEM Service
Filename: "{app}\lumadesk-svc.exe"; Parameters: "--install"; Tasks: installsvc; Flags: runhidden waituntilterminated
Filename: "sc"; Parameters: "start LumaDeskSvc"; Tasks: installsvc; Flags: runhidden
; Launch Host UI after finish
Filename: "{app}\{#MyAppExeName}"; Description: "立即启动 {#MyAppName}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "sc"; Parameters: "stop LumaDeskSvc"; Flags: runhidden
Filename: "{app}\lumadesk-svc.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated
Filename: "netsh"; Parameters: "advfirewall firewall delete rule name=""Strata Remote UDP"""; Flags: runhidden
