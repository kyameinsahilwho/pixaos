; PixaCast NSIS installer hooks (tauri.conf.json > bundle > windows > nsis > installerHooks).
;
; Before files are replaced or removed, ask a running PixaCast to close the way its X button does
; (WM_CLOSE to the main window): the app then stops a running cast cleanly (the sender says BYE to the
; projector) and its kill-on-close job object takes pixacast.exe down with it. Then wait up to 10 s
; for the single-instance mutex to go away. PixaCast never elevates, so the unelevated per-user
; installer can always reach it; Tauri's own CheckIfAppIsRunning still runs after this as a backstop.
;
; The window class and mutex name must equal the release values in src/util.rs
; (MAIN_WINDOW_CLASS, INSTANCE_MUTEX).

!include LogicLib.nsh

!macro PIXACAST_CLOSE_RUNNING
  Push $0
  Push $1
  Push $2
  FindWindow $0 "PixaCastMainWindow"
  ${If} $0 <> 0
    DetailPrint "Closing PixaCast..."
    ; WM_CLOSE = 0x0010, SMTO_ABORTIFHUNG, 5 s.
    System::Call 'user32::SendMessageTimeoutW(p r0, i 0x0010, p 0, p 0, i 2, i 5000, *p .r2)'
    StrCpy $2 0
    ${Do}
      Sleep 200
      IntOp $2 $2 + 1
      ; SYNCHRONIZE = 0x00100000. Handle -> still running; access denied (5) -> still running.
      System::Call 'kernel32::OpenMutexW(i 0x00100000, i 0, w "Local\com.pixaos.pixacast.instance") p .r0 ?e'
      Pop $1
      ${If} $0 <> 0
        System::Call 'kernel32::CloseHandle(p r0)'
      ${ElseIf} $1 <> 5
        ${ExitDo}
      ${EndIf}
    ${LoopUntil} $2 >= 50
    ; Let WebView2 and the sender let go of their files too.
    Sleep 500
  ${EndIf}
  Pop $2
  Pop $1
  Pop $0
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro PIXACAST_CLOSE_RUNNING
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro PIXACAST_CLOSE_RUNNING
!macroend
