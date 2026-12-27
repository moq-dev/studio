; The Windows installer, compiled by build.sh, which defines Version, Exe,
; Vcam, VcamHash, VcamSetup and Icon. It installs for the current user alone, so it never asks for an
; administrator, and is unsigned.
;
; Uninstalling removes only what this script installs. Shows, settings, and the
; browser profile (%APPDATA%\moq-studio), recordings, and relay tokens stay, so
; add no [UninstallDelete] entry for them.

[Setup]
; Never change AppId: an upgrade finds the installed copy by it, and a new one
; would install a second Studio beside the first. It names no product, so a
; rename keeps it.
AppId={{B37FD4AF-6983-4FFA-9C97-89598CDA29F7}
AppName=kixel.live Studio
AppVersion={#Version}
AppPublisher=kixel.live
AppPublisherURL=https://github.com/moq-dev/studio
VersionInfoVersion={#Version}
SetupArchitecture=x64
; Windows 10 1903, the first to read the UTF-8 code page moq-studio.manifest
; sets.
MinVersion=10.0.18362
PrivilegesRequired=lowest
DefaultDirName={autopf}\moq-studio
DisableProgramGroupPage=yes
WizardStyle=modern dynamic
SetupIconFile={#Icon}
UninstallDisplayIcon={app}\moq-studio.exe
Compression=lzma2/max
SolidCompression=yes
; main.rs holds this mutex while Studio runs. Setup and Uninstall then ask for
; it to be closed, or stop when silent, rather than end a stream themselves.
AppMutex=moq-studio-running
CloseApplications=no

[Files]
Source: "{#Exe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Vcam}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#VcamHash}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#VcamSetup}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\kixel.live Studio"; Filename: "{app}\moq-studio.exe"

[Run]
Filename: "{app}\moq-studio.exe"; Description: "{cm:LaunchProgram,kixel.live Studio}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; The helper asks for UAC only when this installation owns a machine-wide
; registration. It removes the registration and stale staged generations
; before Inno deletes the per-user files.
Filename: "{app}\moq-studio-vcam-setup.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated skipifdoesntexist
