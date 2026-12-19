#define AppName "DisplayStretch"
#define AppExe "displaystretch.exe"
#define AppVersion GetStringFileInfo(SourcePath + "..\target\release\" + AppExe, "ProductVersion")
#if AppVersion == ""
  #error Build the x64 release with Windows version resources first.
#endif

[Setup]
AppId={{3D984DA0-59B1-4119-A42B-14F68C221F56}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppName}
VersionInfoVersion={#AppVersion}.0
VersionInfoDescription=DisplayStretch 安装程序
DefaultDirName={localappdata}\Programs\{#AppName}
DefaultGroupName={#AppName}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041
DisableProgramGroupPage=yes
DisableWelcomePage=no
WizardStyle=modern
SetupIconFile=..\assets\displaystretch.ico
UninstallDisplayIcon={app}\{#AppExe}
OutputDir=..\dist
OutputBaseFilename=DisplayStretch-{#AppVersion}-windows-x64-Setup
Compression=lzma2/max
SolidCompression=yes
RestartApplications=no
Uninstallable=not ExtractOnly
CreateUninstallRegKey=not ExtractOnly

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\assets\vdd\LICENSE.txt"; DestDir: "{app}"; DestName: "LICENSE-VirtualDisplayDriver.txt"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; Check: not ExtractOnly
Name: "{userdesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Check: not ExtractOnly; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Check: not ExtractOnly; Description: "启动 DisplayStretch"; Flags: nowait postinstall skipifsilent

[LangOptions]
LanguageName=简体中文
LanguageID=$0804
LanguageCodePage=936
DialogFontName=Microsoft YaHei UI
WelcomeFontName=Microsoft YaHei UI

[Messages]
SetupAppTitle=安装
SetupWindowTitle=安装 %1
UninstallAppTitle=卸载
UninstallAppFullTitle=卸载 %1
InformationTitle=提示
ConfirmTitle=确认
ErrorTitle=错误
ExitSetupTitle=退出安装
ExitSetupMessage=安装尚未完成。确定退出安装程序吗？
ButtonBack=< 上一步(&B)
ButtonNext=下一步(&N) >
ButtonInstall=安装(&I)
ButtonOK=确定
ButtonCancel=取消
ButtonYes=是(&Y)
ButtonNo=否(&N)
ButtonFinish=完成(&F)
ButtonBrowse=浏览(&B)…
ButtonWizardBrowse=浏览(&R)…
ButtonNewFolder=新建文件夹
ClickNext=单击“下一步”继续，或单击“取消”退出安装。
BrowseDialogTitle=选择文件夹
BrowseDialogLabel=请选择安装位置，然后单击“确定”。
NewFolderName=新建文件夹
WelcomeLabel1=欢迎安装 [name]
WelcomeLabel2=即将为当前用户安装 [name/ver]。%n%n主屏镜像和窗口捕获可直接使用。虚拟屏模式需要单独安装 Virtual Display Driver。%n%n已有的校准参数和场地配置将会保留。
WizardSelectDir=安装位置
SelectDirDesc=请选择 [name] 的安装位置。
SelectDirLabel3=程序将安装到以下文件夹。
SelectDirBrowseLabel=单击“下一步”继续，或单击“浏览”选择其他文件夹。
DiskSpaceGBLabel=至少需要 [gb] GB 可用磁盘空间。
DiskSpaceMBLabel=至少需要 [mb] MB 可用磁盘空间。
DirExistsTitle=文件夹已存在
DirExists=文件夹 %1 已存在，是否继续安装到该位置？
WizardSelectTasks=快捷方式
SelectTasksDesc=请选择需要的快捷方式。
SelectTasksLabel2=安装程序会在开始菜单添加 [name]。也可以选择在桌面创建快捷方式。
WizardReady=准备安装
ReadyLabel1=安装程序已准备好安装 [name]。
ReadyLabel2a=单击“安装”继续，或单击“上一步”修改设置。
ReadyLabel2b=单击“安装”继续。
ReadyMemoDir=安装位置
ReadyMemoGroup=开始菜单文件夹
ReadyMemoTasks=附加任务
WizardPreparing=正在准备安装
PreparingDesc=正在准备安装 [name]。
ApplicationsFound=以下应用正在使用需要更新的文件，请先关闭它们。
CloseApplications=自动关闭这些应用
DontCloseApplications=不自动关闭
WizardInstalling=正在安装
InstallingLabel=正在安装 [name]，请稍候。
StatusClosingApplications=正在关闭应用…
StatusCreateDirs=正在创建文件夹…
StatusExtractFiles=正在解压文件…
StatusCreateIcons=正在创建快捷方式…
StatusCreateRegistryEntries=正在注册应用…
StatusSavingUninstall=正在保存卸载信息…
StatusRunProgram=正在完成安装…
StatusRollback=正在撤销更改…
FinishedHeadingLabel=[name] 安装完成
FinishedLabelNoIcons=已安装 [name]。
FinishedLabel=可从开始菜单打开 [name]。首次使用时，请先选择目标显示器。
ClickFinish=单击“完成”退出安装程序。
ConfirmUninstall=确定卸载 %1 吗？校准参数和场地配置将会保留。
UninstallStatusLabel=正在移除 %1，请稍候。
WizardUninstalling=正在卸载
StatusUninstalling=正在卸载 %1…
UninstalledAll=已卸载 %1。
UninstalledMost=已卸载 %1。部分文件仍在使用，无法移除。
UninstallDisplayNameMarkCurrentUser=当前用户
UninstallProgram=卸载 %1

[Code]
// Let the package check expand the actual release into a temporary folder.
// Interactive installs always create the normal shortcuts and uninstaller.
function ExtractOnly: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:EXTRACTONLY|0}') = '1');
end;
