; PaperRust Desktop – NSIS hook for the Tauri bundler (bundle.windows.nsis.installerHooks).
;
; Finding from installer test 2026-11-19 (laptop): an update over an older version left the files of the
; previous version behind (UI with hash names: 756 files in light\assets and static\frontend). The
; new uninstaller only knows the files of the new package – after update + uninstall the
; program folder therefore stayed behind.
;
; Remedy: the subfolders that PaperRust brings itself are removed completely before installing and after
; uninstalling. Only these fixed names in the program folder ($INSTDIR) – never the
; data folder (%LOCALAPPDATA%\PaperRust, which is separate). Empty $INSTDIR → do nothing.
;
; Ownership (audit PR-332): the installation folder can be chosen freely, so a folder named "static" or
; "fonts" in it is not necessarily ours. Nothing is removed without proof that $INSTDIR is a PaperRust
; program folder:
;   - the marker file written after every successful installation (PAPERRUST_MARKER), or
;   - an installation made before the marker existed: main program and uninstall.exe present, or the
;     installer's own registry entries name this folder (they survive the uninstall step of an update).
; Without proof the folders are left alone. If one of the six names is already taken there, the
; installation stops before anything is written: installing would mix our files into a foreign folder,
; and a later update or uninstall could no longer tell them apart.
; Files that somebody puts into the six program subfolders of an existing installation later are still
; removed with them (program folders, replaced as a whole on every update).

!define PAPERRUST_MARKER ".paperrust-install"

!macro PAPERRUST_REMOVE_OWN_DIRS
  ${If} "$INSTDIR" != ""
  ${AndIf} ${FileExists} "$INSTDIR\*.*"
    RMDir /r "$INSTDIR\light"
    RMDir /r "$INSTDIR\static"
    RMDir /r "$INSTDIR\pgsql"
    RMDir /r "$INSTDIR\tesseract"
    RMDir /r "$INSTDIR\pdfium"
    RMDir /r "$INSTDIR\fonts"
  ${EndIf}
!macroend

; $R8 = "1" if $INSTDIR is proven to be a PaperRust program folder, else "0". Uses $R7.
!macro PAPERRUST_CHECK_OWNED
  StrCpy $R8 "0"
  ${If} "$INSTDIR" != ""
    ${If} ${FileExists} "$INSTDIR\${PAPERRUST_MARKER}"
      StrCpy $R8 "1"
    ${EndIf}
    ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    ${AndIf} ${FileExists} "$INSTDIR\uninstall.exe"
      StrCpy $R8 "1"
    ${EndIf}
    !ifdef MANUPRODUCTKEY
      ReadRegStr $R7 SHCTX "${MANUPRODUCTKEY}" ""
      ${If} $R7 != ""
      ${AndIf} $R7 == "$INSTDIR"
        StrCpy $R8 "1"
      ${EndIf}
    !endif
    !ifdef UNINSTKEY
      ReadRegStr $R7 SHCTX "${UNINSTKEY}" "InstallLocation"
      ${If} $R7 != ""
        ${If} $R7 == "$INSTDIR"
        ${OrIf} $R7 == "$\"$INSTDIR$\""
          StrCpy $R8 "1"
        ${EndIf}
      ${EndIf}
    !endif
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  ; first check whether the app is still running (otherwise files would be locked and half-deleted)
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  Push $R7
  Push $R8
  !insertmacro PAPERRUST_CHECK_OWNED
  ${If} $R8 == "1"
    !insertmacro PAPERRUST_REMOVE_OWN_DIRS
  ${Else}
    ; not a PaperRust folder: remove nothing, and do not install on top of foreign folders
    ${If} ${FileExists} "$INSTDIR\light\*.*"
    ${OrIf} ${FileExists} "$INSTDIR\static\*.*"
    ${OrIf} ${FileExists} "$INSTDIR\pgsql\*.*"
    ${OrIf} ${FileExists} "$INSTDIR\tesseract\*.*"
    ${OrIf} ${FileExists} "$INSTDIR\pdfium\*.*"
    ${OrIf} ${FileExists} "$INSTDIR\fonts\*.*"
      MessageBox MB_OK|MB_ICONSTOP "The target folder already contains a subfolder named light, static, pgsql, tesseract, pdfium or fonts that does not belong to PaperRust. Nothing was changed. Please choose an empty folder.$\r$\n$\r$\nIm Zielordner liegt bereits ein Unterordner namens light, static, pgsql, tesseract, pdfium oder fonts, der nicht von PaperRust stammt. Es wurde nichts angetastet. Bitte einen leeren Ordner als Ziel nehmen.$\r$\n$\r$\n$INSTDIR" /SD IDOK
      SetErrorLevel 2
      Abort "PaperRust: target folder contains foreign subfolders - nothing was changed."
    ${EndIf}
  ${EndIf}
  Pop $R8
  Pop $R7
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; proof of ownership for the next update and for the uninstaller
  Push $R8
  ClearErrors
  FileOpen $R8 "$INSTDIR\${PAPERRUST_MARKER}" w
  ${IfNot} ${Errors}
    FileWrite $R8 "PaperRust program folder (written by the installer). The subfolders light, static, pgsql, tesseract, pdfium and fonts are replaced on every update and removed on uninstall.$\r$\n"
    FileClose $R8
  ${EndIf}
  Pop $R8
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; only a folder this installer marked as its own is cleaned
  ${If} "$INSTDIR" != ""
  ${AndIf} ${FileExists} "$INSTDIR\${PAPERRUST_MARKER}"
    !insertmacro PAPERRUST_REMOVE_OWN_DIRS
    Delete "$INSTDIR\${PAPERRUST_MARKER}"
  ${EndIf}
  ; remove the program folder only if it is empty now (the user's own files stay)
  ${If} "$INSTDIR" != ""
    RMDir "$INSTDIR"
  ${EndIf}
!macroend
