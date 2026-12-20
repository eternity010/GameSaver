!macro NSIS_HOOK_PREINSTALL
  ; 覆盖或升级安装前先停止已运行的只读 ETW 守护服务，避免 gamesaver-daemon.exe 被占用
  nsExec::ExecToLog '"$SYSDIR\sc.exe" stop GameSaverNextDaemon'
  Sleep 1000
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; 幂等注册（或更新二进制路径）并立即启动只读内核 ETW 守护服务
  ${If} ${FileExists} "$INSTDIR\gamesaver-daemon.exe"
    nsExec::ExecToLog '"$INSTDIR\gamesaver-daemon.exe" --install'
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; 卸载前先停止并删除 Windows Service，彻底释放文件句柄且不留残留
  ${If} ${FileExists} "$INSTDIR\gamesaver-daemon.exe"
    nsExec::ExecToLog '"$INSTDIR\gamesaver-daemon.exe" --uninstall'
  ${Else}
    nsExec::ExecToLog '"$SYSDIR\sc.exe" stop GameSaverNextDaemon'
    Sleep 1000
    nsExec::ExecToLog '"$SYSDIR\sc.exe" delete GameSaverNextDaemon'
  ${EndIf}
!macroend
