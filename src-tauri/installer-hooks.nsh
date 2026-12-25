; Tauri gives an associated file type the icon of the .exe; disk images have their own.
; The key is the "name" of the fileAssociations entry in tauri.conf.json. The
; uninstaller deletes it with the association.
!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr SHCTX "Software\Classes\Commodore disk image\DefaultIcon" "" "$\"$INSTDIR\cbm-disk.ico$\",0"
  WriteRegStr SHCTX "Software\Classes\Amiga disk image\DefaultIcon" "" "$\"$INSTDIR\amiga-disk.ico$\",0"
  ; Explorer shows the new icon at once
  !insertmacro UPDATEFILEASSOC
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro UPDATEFILEASSOC
!macroend

; FileStar was called FtpStar up to 0.9.8. Its folder and registry keys carry the
; name, so Windows would keep the old program next to the new one: take it off
; first. The settings are in %APPDATA%\hu.ftpstar.app, which both use; the silent
; uninstall leaves them.
!macro NSIS_HOOK_PREINSTALL
  ReadRegStr $R8 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FtpStar" "InstallLocation"
  ${If} $R8 != ""
    ; it is stored in quotes
    StrCpy $R9 $R8 1
    ${If} $R9 == '"'
      StrCpy $R8 $R8 -1 1
    ${EndIf}
    ${If} ${FileExists} "$R8\uninstall.exe"
    ${AndIf} ${FileExists} "$R8\ftpstar.exe"
      !insertmacro CheckIfAppIsRunning "$R8\ftpstar.exe" "FtpStar"
      ; _?= makes it wait, but then it cannot delete itself
      ExecWait '"$R8\uninstall.exe" /S _?=$R8'
      Delete "$R8\uninstall.exe"
      RMDir "$R8"
      DeleteRegKey HKCU "Software\ftpstar\FtpStar"
      DeleteRegKey /ifempty HKCU "Software\ftpstar"
    ${EndIf}
  ${EndIf}
!macroend
