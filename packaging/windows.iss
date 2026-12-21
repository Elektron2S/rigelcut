#ifndef Version
  #error Version must be set to the Cargo.toml version
#endif
#ifndef PackageName
  #error PackageName must be set to the release asset name without its extension
#endif

[Setup]
AppId=io.github.elektron2s.rigelcut
AppName=RigelCut
AppVersion={#Version}
DefaultDirName={localappdata}\RigelCut
DisableDirPage=no
DisableWelcomePage=no
WizardStyle=modern
; The shortcut goes straight into the Start menu, so there is no folder to choose.
DisableProgramGroupPage=yes
SetupIconFile=..\assets\rigelcut.ico
UninstallDisplayIcon={app}\rigelcut.exe
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename={#PackageName}

[Files]
Source: "..\stage\rigelcut.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\stage\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\stage\LICENSING.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\stage\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\stage\inkscape\rigelcut_send.inx"; DestDir: "{userappdata}\inkscape\extensions\rigelcut"; Flags: ignoreversion
Source: "..\stage\inkscape\rigelcut_send.py"; DestDir: "{userappdata}\inkscape\extensions\rigelcut"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\RigelCut"; Filename: "{app}\rigelcut.exe"; IconFilename: "{app}\rigelcut.exe"

[Registry]
Root: HKCU; Subkey: "Software\Classes\rigelcut"; ValueType: string; ValueData: "URL:RigelCut Protocol"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\rigelcut"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\rigelcut\shell\open\command"; ValueType: string; ValueData: """{app}\rigelcut.exe"" ""%1"""

[Messages]
FinishedLabelNoIcons=Setup has finished installing RigelCut. Open it from the Start menu. If Inkscape was open, restart it to load the Send to RigelCut extension.
