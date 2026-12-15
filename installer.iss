; Bộ cài The Hidden One - Việt hóa (Inno Setup 6). Build bằng dong_goi.ps1, không chạy trực tiếp.
; Cài riêng cho người dùng hiện tại (không cần quyền admin) -> hiện trong Start menu và Settings > Apps.
#ifndef AppVer
  #define AppVer "0.0.0"
#endif
#define AppName "The Hidden One - Việt hóa"
#define RepoUrl "https://github.com/thahnpahm/The-hidden-one-viet-hoa"

[Setup]
AppId={{8F3C2A51-6D4E-4B7A-9C1E-2B5D7F0A3E61}
AppName={#AppName}
AppVersion={#AppVer}
AppVerName={#AppName} {#AppVer}
AppPublisher=thahnpahm
AppPublisherURL={#RepoUrl}
AppSupportURL={#RepoUrl}/issues
AppUpdatesURL={#RepoUrl}/releases
DefaultDirName={localappdata}\Programs\TheHiddenOne-VietHoa
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 bản 2004 trở lên: cần cho việc ẩn khung dịch khỏi ảnh chụp màn hình
MinVersion=10.0.19041
OutputDir=dist
OutputBaseFilename=TheHiddenOne-VietHoa-Setup-v{#AppVer}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\DichGame.exe
SetupIconFile=rust\assets\app.ico
; cài đè hoặc gỡ cài khi app đang chạy -> tự đóng app
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "dist\app\*"; DestDir: "{app}"; Excludes: "thuat_ngu.txt"; Flags: ignoreversion recursesubdirs
; Cài đè bản mới không ghi đè bảng thuật ngữ người dùng đã sửa.
Source: "dist\app\thuat_ngu.txt"; DestDir: "{app}"; Flags: onlyifdoesntexist

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\DichGame.exe"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\DichGame.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\DichGame.exe"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; file app tự tạo khi chạy
Type: files; Name: "{app}\cache.tsv"
Type: files; Name: "{app}\cau_hinh.ini"
