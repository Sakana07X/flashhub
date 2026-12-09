; FlashHub 安装钩子：升级覆盖主程序前的一次优雅收尾等待。
;
; 只做一件事：安装目录里已有主程序（即覆盖升级）时短暂让出 300ms，
; 让刚被用户关闭的进程把文件句柄交还给系统；全新安装时立即继续。
; 不结束任何进程、不按进程名做匹配，也不读写安装目录以外的任何文件。
; IfFileExists 的第三个参数 +2 表示文件不存在时跳过下一行 Sleep。

!macro NSIS_HOOK_PREINSTALL
  IfFileExists "$INSTDIR\flash-hub-desktop.exe" 0 +2
  Sleep 300
!macroend
