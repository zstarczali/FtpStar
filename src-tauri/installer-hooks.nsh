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
