; Safe upgrade, repair, recovery and removal for the per-user install.
;
; A new payload is extracted to "$INSTDIR.new", then swapped in: the live
; directory is renamed to "$INSTDIR.old" and ".new" takes its name. A record in
; HKCU and two file lists in "$INSTDIR.setup" let any later run finish or undo an
; interrupted swap. Only files named by a list whose SHA-256 was recorded are
; ever deleted, directories are removed only when empty, and no process is stopped.
;
; Exit codes: 2 Nexus (or another setup) is running; 3 refused before changing
; anything; 4 the update or removal failed.
;
; $0-$9 and $R0-$R9 are scratch across these functions.

!define NEXUS_NEW "$INSTDIR.new"
!define NEXUS_OLD "$INSTDIR.old"
!define NEXUS_SETUP "$INSTDIR.setup"
!define NEXUS_TXKEY "${MANUPRODUCTKEY}\Setup"
; A list is held as fixed slots of 260 characters, sorted, for binary search.
!define NEXUS_SLOT 520
!define NEXUS_SLOTS 32768
!define NEXUS_LIST_BYTES 17039360

Var NexusRunning
Var NexusListBase
Var NexusListCount
Var NexusRoot
Var NexusStrict
Var NexusBad
Var NexusOwned
Var NexusOwnedVersion
Var NexusPhase
Var NexusNewVersion
Var NexusNewDigest
Var NexusOldDigest

!macro NexusFail code message
  SetErrorLevel ${code}
  MessageBox MB_OK|MB_ICONSTOP "${message}" /SD IDOK
  Quit
!macroend

!macro NexusShared un

; Sets $NexusRunning. The plugin answers 0 for running and 1 for absent. It also
; answers "absent" when it cannot list processes, so the image is opened for
; writing too, which Windows refuses while it runs.
Function ${un}NexusDetectRunning
  nsis_tauri_utils::FindProcessCurrentUser "${MAINBINARYNAME}.exe"
  Pop $0
  StrCpy $NexusRunning 1
  StrCmp $0 1 0 done
  IfFileExists "$INSTDIR\${MAINBINARYNAME}.exe" 0 absent
  StrCpy $1 "$INSTDIR\${MAINBINARYNAME}.exe"
  System::Call 'kernel32::CreateFileW(w r1, i 0x40000000, i 7, p 0, i 3, i 0x80, p 0) i .r0'
  IntCmp $0 -1 done
  System::Call 'kernel32::CloseHandle(i r0)'
  absent:
  StrCpy $NexusRunning 0
  done:
FunctionEnd

Function ${un}RefuseIfRunning
  Call ${un}NexusDetectRunning
  ${If} $NexusRunning = 1
    !insertmacro NexusFail 2 "${PRODUCTNAME} is running. Close it, then run this again."
  ${EndIf}
FunctionEnd

; One setup or uninstaller at a time. The handle closes with the process.
Function ${un}NexusLock
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Global\NexusAIDesktopSetup") p .r0 ?e'
  Pop $1
  ${If} $0 == 0
  ${OrIf} $1 = 183
    !insertmacro NexusFail 2 "Another ${PRODUCTNAME} setup or uninstall is running."
  ${EndIf}
FunctionEnd

; $0 = a path that must be a real directory if it exists.
Function ${un}NexusRequirePlainDir
  System::Call 'kernel32::GetFileAttributesW(w r0) i .r1'
  IntCmp $1 -1 done
  IntOp $2 $1 & 0x410
  IntCmp $2 0x10 done
  !insertmacro NexusFail 3 "Nothing was changed: this is a link or not a folder.$\r$\n$0"
  done:
FunctionEnd

Function ${un}NexusCheckLocations
  StrCpy $0 "$LOCALAPPDATA"
  Call ${un}NexusRequirePlainDir
  StrCpy $0 "$LOCALAPPDATA\Programs"
  Call ${un}NexusRequirePlainDir
  StrCpy $0 "$INSTDIR"
  Call ${un}NexusRequirePlainDir
  StrCpy $0 "${NEXUS_NEW}"
  Call ${un}NexusRequirePlainDir
  StrCpy $0 "${NEXUS_OLD}"
  Call ${un}NexusRequirePlainDir
  StrCpy $0 "${NEXUS_SETUP}"
  Call ${un}NexusRequirePlainDir
FunctionEnd

; $0 = file. $1 = its SHA-256 in hex, or "". Leaves $0 and $3 alone.
Function ${un}NexusHash
  StrCpy $1 ""
  System::Call 'kernel32::CreateFileW(w r0, i 0x80000000, i 1, p 0, i 3, i 0x80, p 0) i .r2'
  IntCmp $2 -1 done
  ; PROV_RSA_AES, CRYPT_VERIFYCONTEXT, CALG_SHA_256
  System::Call 'advapi32::CryptAcquireContextW(*p .r19, p 0, p 0, i 24, i 0xF0000000) i .r4'
  IntCmp $4 0 close
  System::Call 'advapi32::CryptCreateHash(p r19, i 0x800c, p 0, i 0, *p .r5) i .r4'
  IntCmp $4 0 release
  System::Alloc 65536
  Pop $6
  read:
    System::Call 'kernel32::ReadFile(i r2, p r6, i 65536, *i .r7, p 0) i .r4'
    IntCmp $4 0 free
    IntCmp $7 0 digest
    System::Call 'advapi32::CryptHashData(p r5, p r6, i r7, i 0) i .r4'
    IntCmp $4 0 free
    Goto read
  digest:
    StrCpy $7 32
    System::Call 'advapi32::CryptGetHashParam(p r5, i 2, p r6, *i r7r7, i 0) i .r4'
    IntCmp $4 0 free
    StrCpy $8 0
  byte:
    IntOp $9 $6 + $8
    System::Call '*$9(&i1 .r4)'
    IntOp $4 $4 & 0xFF
    IntFmt $4 "%02x" $4
    StrCpy $1 "$1$4"
    IntOp $8 $8 + 1
    IntCmp $8 32 0 byte
  free:
    System::Free $6
    System::Call 'advapi32::CryptDestroyHash(p r5)'
  release:
    System::Call 'advapi32::CryptReleaseContext(p r19, i 0)'
  close:
    System::Call 'kernel32::CloseHandle(i r2)'
  done:
FunctionEnd

; $0 = list file. Fills the slots; $NexusListCount stays 0 if any line is not a
; plain relative path, or the lines are not strictly ascending without regard to
; case, which also means no file is named twice.
Function ${un}NexusLoadList
  StrCpy $NexusListCount 0
  ${If} $NexusListBase != ""
    System::Free $NexusListBase
  ${EndIf}
  System::Alloc ${NEXUS_LIST_BYTES}
  Pop $NexusListBase
  ClearErrors
  FileOpen $2 $0 r
  IfErrors done
  StrCpy $3 0
  line:
    ClearErrors
    FileRead $2 $1
    IfErrors end
    StrCpy $4 $1 "" -2
    StrCmp $4 "$\r$\n" 0 invalid
    StrCpy $1 $1 -2
    StrLen $4 $1
    IntCmp $4 0 invalid
    IntCmp $4 240 0 0 invalid
    ; Streams, drives, wildcards and "~" short names.
    StrCpy $5 '/:*?"<>|~'
    System::Call 'shlwapi::StrCSpnW(w r1, w r5) i .r6'
    IntCmp $6 $4 0 invalid invalid
    ; Empty, "." and ".." segments, and names ending in "." or " ".
    StrCpy $5 "\$1\"
    StrCpy $6 "\\"
    System::Call 'shlwapi::StrStrW(w r5, w r6) p .r7'
    IntCmp $7 0 0 invalid invalid
    StrCpy $6 ".\"
    System::Call 'shlwapi::StrStrW(w r5, w r6) p .r7'
    IntCmp $7 0 0 invalid invalid
    StrCpy $6 " \"
    System::Call 'shlwapi::StrStrW(w r5, w r6) p .r7'
    IntCmp $7 0 0 invalid invalid
    IntCmp $3 0 store
    IntOp $6 $3 - 1
    IntOp $6 $6 * ${NEXUS_SLOT}
    IntOp $6 $6 + $NexusListBase
    System::Call 'kernel32::CompareStringOrdinal(p r6, i -1, w r1, i -1, i 1) i .r4'
    IntCmp $4 1 0 invalid invalid
  store:
    IntCmp $3 ${NEXUS_SLOTS} invalid 0 invalid
    IntOp $6 $3 * ${NEXUS_SLOT}
    IntOp $6 $6 + $NexusListBase
    System::Call 'kernel32::lstrcpynW(p r6, w r1, i 260) p'
    IntOp $3 $3 + 1
    Goto line
  end:
  StrCpy $NexusListCount $3
  invalid:
  FileClose $2
  done:
FunctionEnd

; $R2 = name. $R3 = index of the first entry not below it, $R4 = 1 if equal.
Function ${un}NexusFind
  StrCpy $R3 0
  StrCpy $R4 0
  StrCpy $R5 $NexusListCount
  next:
    IntCmp $R3 $R5 done 0 done
    IntOp $R6 $R3 + $R5
    IntOp $R6 $R6 / 2
    IntOp $R7 $R6 * ${NEXUS_SLOT}
    IntOp $R7 $R7 + $NexusListBase
    System::Call 'kernel32::CompareStringOrdinal(p r17, i -1, w r12, i -1, i 1) i .r18'
    IntCmp $R8 2 equal below above
  below:
    IntOp $R3 $R6 + 1
    Goto next
  above:
    StrCpy $R5 $R6
    Goto next
  equal:
  StrCpy $R3 $R6
  StrCpy $R4 1
  done:
FunctionEnd

; $0 = list file, $3 = the SHA-256 recorded for it. Loads it; $NexusBad names it
; when it is missing, not the recorded one or not valid.
Function ${un}NexusTryOpenList
  StrCpy $NexusBad $0
  Call ${un}NexusHash
  ${If} $1 == ""
  ${OrIf} $1 != $3
    Return
  ${EndIf}
  Call ${un}NexusLoadList
  StrCpy $R2 "${MAINBINARYNAME}.exe"
  Call ${un}NexusFind
  StrCpy $1 $R4
  StrCpy $R2 "install-manifest.txt"
  Call ${un}NexusFind
  IntOp $1 $1 + $R4
  StrCpy $R2 "uninstall.exe"
  Call ${un}NexusFind
  ${If} $1 = 2
  ${AndIf} $R4 <> 1
    StrCpy $NexusBad ""
  ${EndIf}
FunctionEnd

Function ${un}NexusOpenList
  Call ${un}NexusTryOpenList
  ${If} $NexusBad != ""
    !insertmacro NexusFail 3 "Nothing was changed: this file list is missing, altered or not valid.$\r$\n$NexusBad"
  ${EndIf}
FunctionEnd

; Stack: a directory below $NexusRoot, "" or ending in "\". Stops at the first
; link or unreadable directory, and, when $NexusStrict is 1, at the first item the
; list does not name. $NexusBad names it.
Function ${un}NexusWalk
  Exch $8
  Push $R0
  Push $9
  FindFirst $R0 $9 "$NexusRoot\$8*.*"
  StrCmp $9 "" unreadable
  item:
    StrCmp $9 "" close
    StrCmp $9 "." skip
    StrCmp $9 ".." skip
    StrCpy $0 "$NexusRoot\$8$9"
    System::Call 'kernel32::GetFileAttributesW(w r0) i .r1'
    IntCmp $1 -1 bad
    IntOp $2 $1 & 0x400
    IntCmp $2 0 0 bad bad
    IntOp $2 $1 & 0x10
    IntCmp $2 0 file
    ${If} $NexusStrict = 1
      ; Some entry must start with this directory's name and "\".
      StrCpy $R2 "$8$9\"
      Call ${un}NexusFind
      IntCmp $R3 $NexusListCount bad 0 bad
      StrLen $R6 $R2
      IntOp $R7 $R3 * ${NEXUS_SLOT}
      IntOp $R7 $R7 + $NexusListBase
      System::Call 'kernel32::CompareStringOrdinal(p r17, i r16, w r12, i r16, i 1) i .r18'
      IntCmp $R8 2 0 bad bad
    ${EndIf}
    Push "$8$9\"
    Call ${un}NexusWalk
    StrCmp $NexusBad "" skip close
  file:
    ${If} $NexusStrict = 1
    ${AndIf} "$8$9" != "uninstall.exe"
      StrCpy $R2 "$8$9"
      Call ${un}NexusFind
      IntCmp $R4 1 0 bad bad
    ${EndIf}
  skip:
    FindNext $R0 $9
    Goto item
  unreadable:
  bad:
    StrCpy $NexusBad "$NexusRoot\$8$9"
  close:
  FindClose $R0
  Pop $9
  Pop $R0
  Pop $8
FunctionEnd

Function ${un}NexusCheckTree
  StrCpy $NexusBad ""
  StrCpy $0 $NexusRoot
  Call ${un}NexusRequirePlainDir
  Push ""
  Call ${un}NexusWalk
  ${If} $NexusBad != ""
    !insertmacro NexusFail 3 "Nothing was changed: Setup found a link, or something it did not install.$\r$\n$NexusBad"
  ${EndIf}
FunctionEnd

; Removes what the loaded list names below $NexusRoot, which the caller has just
; checked. The list file and the uninstaller go last, so an interrupted removal
; can be repeated. $NexusBad names a listed file that stayed.
Function ${un}RemoveByManifest
  StrCpy $NexusBad ""
  StrCpy $R9 $NexusListCount
  entry:
    IntOp $R9 $R9 - 1
    IntCmp $R9 0 0 listed 0
    IntOp $R8 $R9 * ${NEXUS_SLOT}
    IntOp $R8 $R8 + $NexusListBase
    System::Call 'kernel32::lstrcpynW(w .r8, p r18, i 260) p'
    StrCmp $8 "install-manifest.txt" entry
    StrCpy $0 "$NexusRoot\$8"
    System::Call 'kernel32::GetFileAttributesW(w r0) i .r1'
    IntCmp $1 -1 parent
    IntOp $2 $1 & 0x410
    IntCmp $2 0 0 kept kept
    ClearErrors
    Delete $0
    IfErrors kept
  parent:
    System::Call 'shlwapi::PathRemoveFileSpecW(w r8r8) i .r1'
    StrCmp $8 "" entry
    ClearErrors
    ; Not recursive: it stops at the first directory that still holds something.
    RMDir "$NexusRoot\$8"
    IfErrors entry parent
  kept:
    StrCpy $NexusBad $0
    Goto entry
  listed:
  StrCmp $NexusBad "" 0 done
  ClearErrors
  Delete "$NexusRoot\install-manifest.txt"
  ${If} ${Errors}
    StrCpy $NexusBad "$NexusRoot\install-manifest.txt"
    Goto done
  ${EndIf}
  ; An uninstaller run in place (_?=) cannot delete itself.
  Delete "$NexusRoot\uninstall.exe"
  RMDir "$NexusRoot"
  done:
FunctionEnd

; Sets $R2: "absent", "ours", "foreign", or "partial" when an interrupted write
; left only some of our own values.
Function ${un}NexusReadRegistration
  ReadRegStr $3 HKCU "${UNINSTKEY}" "DisplayName"
  ReadRegStr $4 HKCU "${UNINSTKEY}" "InstallLocation"
  ReadRegStr $5 HKCU "${UNINSTKEY}" "UninstallString"
  StrCpy $R2 "absent"
  StrCmp "$3$4$5" "" done
  StrCpy $R2 "foreign"
  ${If} $3 != ""
  ${AndIf} $3 != "${PRODUCTNAME}"
    Goto done
  ${EndIf}
  ${If} $4 != ""
  ${AndIf} $4 != '"$INSTDIR"'
    Goto done
  ${EndIf}
  ${If} $5 != ""
  ${AndIf} $5 != '"$INSTDIR\uninstall.exe"'
    Goto done
  ${EndIf}
  StrCpy $R2 "partial"
  ${If} $3 != ""
  ${AndIf} $4 != ""
  ${AndIf} $5 != ""
    StrCpy $R2 "ours"
  ${EndIf}
  done:
FunctionEnd

; Registers $NexusNewVersion and $NexusNewDigest. The caller tests the error flag.
Function ${un}NexusRegister
  ClearErrors
  WriteRegStr HKCU "${MANUPRODUCTKEY}" "" $INSTDIR
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\""
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "$NexusNewVersion"
  WriteRegStr HKCU "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr HKCU "${UNINSTKEY}" "MainBinaryName" "${MAINBINARYNAME}.exe"
  WriteRegStr HKCU "${UNINSTKEY}" "ManifestSha256" "$NexusNewDigest"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" "1"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" "1"
  IntFmt $0 "0x%08X" ${ESTIMATEDSIZE}
  WriteRegDWORD HKCU "${UNINSTKEY}" "EstimatedSize" "$0"
  !if "${HOMEPAGE}" != ""
    WriteRegStr HKCU "${UNINSTKEY}" "URLInfoAbout" "${HOMEPAGE}"
    WriteRegStr HKCU "${UNINSTKEY}" "URLUpdateInfo" "${HOMEPAGE}"
    WriteRegStr HKCU "${UNINSTKEY}" "HelpLink" "${HOMEPAGE}"
  !endif
FunctionEnd

; The record keeps the replaced version's number and list digest, so that a
; restored version is registered as what it is.
Function ${un}NexusRegisterPrevious
  StrCpy $0 "$INSTDIR\install-manifest.txt"
  Call ${un}NexusHash
  Call ${un}NexusReadRegistration
  ReadRegStr $NexusNewVersion HKCU "${NEXUS_TXKEY}" "OldVersion"
  ${If} $1 != $NexusOldDigest
  ${OrIf} $R2 == "foreign"
    Return
  ${EndIf}
  ReadRegStr $3 HKCU "${UNINSTKEY}" "DisplayVersion"
  ReadRegStr $4 HKCU "${UNINSTKEY}" "ManifestSha256"
  ; A rollback before the swap never touched the entry: leave it as it is.
  ${If} $R2 == "ours"
  ${AndIf} $3 == $NexusNewVersion
  ${AndIf} $4 == $NexusOldDigest
    Return
  ${EndIf}
  StrCpy $NexusNewDigest $NexusOldDigest
  Call ${un}NexusRegister
  ${If} ${Errors}
    !insertmacro NexusFail 4 "The previous version is in place but could not be registered. Run Setup again."
  ${EndIf}
FunctionEnd

; Every file the new list names, and the uninstaller, which it may not name, is
; below $NexusRoot. $NexusBad names one that is not.
Function ${un}CheckComplete
  StrCpy $0 "${NEXUS_SETUP}\new.manifest"
  StrCpy $3 $NexusNewDigest
  Call ${un}NexusOpenList
  StrCpy $0 "$NexusRoot\uninstall.exe"
  System::Call 'kernel32::GetFileAttributesW(w r0) i .r1'
  IntCmp $1 -1 absent
  IntOp $2 $1 & 0x410
  IntCmp $2 0 0 absent absent
  StrCpy $R9 0
  entry:
    IntCmp $R9 $NexusListCount done 0 done
    IntOp $R8 $R9 * ${NEXUS_SLOT}
    IntOp $R8 $R8 + $NexusListBase
    System::Call 'kernel32::lstrcpynW(w .r8, p r18, i 260) p'
    IntOp $R9 $R9 + 1
    StrCpy $0 "$NexusRoot\$8"
    System::Call 'kernel32::GetFileAttributesW(w r0) i .r1'
    IntCmp $1 -1 absent
    IntOp $2 $1 & 0x410
    IntCmp $2 0 entry
  absent:
    StrCpy $NexusBad $0
  done:
FunctionEnd

; $0 = phase. Flushed so that it is on disk before the next rename.
Function ${un}NexusSetPhase
  ClearErrors
  WriteRegStr HKCU "${NEXUS_TXKEY}" "Phase" $0
  ${If} ${Errors}
    !insertmacro NexusFail 4 "Setup could not record its progress."
  ${EndIf}
  System::Call 'advapi32::RegFlushKey(p 0x80000001)'
FunctionEnd

; Renames $0 to $1 and sets $R0 to 1 on success. A virus scanner can hold newly
; written files for a few seconds.
Function ${un}NexusRename
  StrCpy $R0 0
  StrCpy $R1 0
  try:
    ClearErrors
    Rename $0 $1
    IfErrors 0 renamed
    IntOp $R1 $R1 + 1
    IntCmp $R1 20 done
    Sleep 500
    Goto try
  renamed:
  StrCpy $R0 1
  done:
FunctionEnd

; The record shows that the lists in ".setup" are ours: without it they stay.
Function ${un}NexusEndTransaction
  ReadRegStr $0 HKCU "${NEXUS_TXKEY}" "NewVersion"
  ${If} $0 == ""
    Return
  ${EndIf}
  DeleteRegValue HKCU "${NEXUS_TXKEY}" "Phase"
  System::Call 'advapi32::RegFlushKey(p 0x80000001)'
  Delete "${NEXUS_SETUP}\new.manifest"
  Delete "${NEXUS_SETUP}\old.manifest"
  RMDir "${NEXUS_SETUP}"
  ${If} ${FileExists} "${NEXUS_SETUP}\new.manifest"
  ${OrIf} ${FileExists} "${NEXUS_SETUP}\old.manifest"
    Return
  ${EndIf}
  DeleteRegKey HKCU "${NEXUS_TXKEY}"
FunctionEnd

; Removes the replaced payload by its own list. $NexusBad names what stayed. The
; new version is already committed here, so nothing in this path quits.
Function ${un}NexusRetireOld
  StrCpy $NexusBad ""
  IfFileExists "${NEXUS_OLD}\*.*" 0 done
  StrCpy $0 "${NEXUS_SETUP}\old.manifest"
  StrCpy $3 $NexusOldDigest
  Call ${un}NexusTryOpenList
  StrCmp $NexusBad "" 0 done
  StrCpy $NexusRoot "${NEXUS_OLD}"
  StrCpy $0 $NexusRoot
  System::Call 'kernel32::GetFileAttributesW(w r0) i .r1'
  IntOp $2 $1 & 0x410
  ${If} $2 <> 0x10
    StrCpy $NexusBad $NexusRoot
    Goto done
  ${EndIf}
  ; Only links are refused here: removal is by name, so anything else stays.
  StrCpy $NexusStrict 0
  Push ""
  Call ${un}NexusWalk
  StrCmp $NexusBad "" 0 done
  Call ${un}RemoveByManifest
  IfFileExists "${NEXUS_OLD}\*.*" 0 done
  ${If} $NexusBad == ""
    StrCpy $NexusBad "${NEXUS_OLD}"
  ${EndIf}
  done:
FunctionEnd

; Brings an interrupted install to one owned, registered state, or to the state
; before it. Everything it would change is checked first.
Function ${un}RecoverInterrupted
  Call ${un}NexusCheckLocations
  ReadRegStr $0 HKCU "${NEXUS_TXKEY}" "Phase"
  ${If} $0 == ""
    ${If} ${FileExists} "${NEXUS_NEW}"
    ${OrIf} ${FileExists} "${NEXUS_OLD}"
      !insertmacro NexusFail 3 "Nothing was changed: Setup has no record of these folders. Move them away and try again.$\r$\n${NEXUS_NEW}$\r$\n${NEXUS_OLD}"
    ${EndIf}
    ; Lists left by a run stopped before its first record or after its last.
    Call ${un}NexusEndTransaction
    Return
  ${EndIf}
  StrCpy $NexusPhase $0
  ReadRegStr $NexusNewVersion HKCU "${NEXUS_TXKEY}" "NewVersion"
  ReadRegStr $NexusNewDigest HKCU "${NEXUS_TXKEY}" "NewDigest"
  ReadRegStr $NexusOldDigest HKCU "${NEXUS_TXKEY}" "OldDigest"
  ${If} $NexusPhase != "extract"
  ${AndIf} $NexusPhase != "swap"
  ${AndIf} $NexusPhase != "committed"
    !insertmacro NexusFail 3 "Nothing was changed: the record of an earlier setup is not valid."
  ${EndIf}

  ; In "committed" the old tree is only being removed, and NexusRetireOld checks
  ; it without refusing, so that a leftover cannot block uninstall.
  ${If} $NexusPhase != "committed"
  ${AndIf} ${FileExists} "${NEXUS_OLD}\*.*"
    StrCpy $0 "${NEXUS_SETUP}\old.manifest"
    StrCpy $3 $NexusOldDigest
    Call ${un}NexusOpenList
    StrCpy $NexusRoot "${NEXUS_OLD}"
    StrCpy $NexusStrict 1
    Call ${un}NexusCheckTree
  ${EndIf}
  ; With neither folder there, the live directory is the new payload or, if
  ; ".new" was removed by hand, still the old one.
  ${If} $NexusPhase == "swap"
  ${AndIfNot} ${FileExists} "${NEXUS_NEW}"
  ${AndIfNot} ${FileExists} "${NEXUS_OLD}"
    StrCpy $0 "$INSTDIR\install-manifest.txt"
    Call ${un}NexusHash
    ${If} $1 == $NexusOldDigest
    ${AndIf} $NexusOldDigest != ""
    ${AndIf} $1 != $NexusNewDigest
      StrCpy $0 "extract"
      Call ${un}NexusSetPhase
      StrCpy $NexusPhase "extract"
    ${EndIf}
  ${EndIf}

  ; The new list is read only when a tree has to be checked against it.
  StrCpy $1 0
  ${If} ${FileExists} "${NEXUS_NEW}\*.*"
    StrCpy $1 1
  ${ElseIf} $NexusPhase == "swap"
  ${AndIf} ${FileExists} "$INSTDIR\*.*"
    StrCpy $1 1
  ${EndIf}
  ${If} $1 = 1
    StrCpy $0 "${NEXUS_SETUP}\new.manifest"
    StrCpy $3 $NexusNewDigest
    Call ${un}NexusOpenList
  ${EndIf}
  ${If} ${FileExists} "${NEXUS_NEW}\*.*"
    StrCpy $NexusRoot "${NEXUS_NEW}"
    StrCpy $NexusStrict 1
    Call ${un}NexusCheckTree
  ${EndIf}

  ${If} $NexusPhase == "swap"
    ${IfNot} ${FileExists} "${NEXUS_NEW}"
    ${AndIf} ${FileExists} "$INSTDIR\*.*"
      ; The new payload has the live name. It is kept only if it is still what
      ; was extracted, with every file there.
      StrCpy $NexusRoot "$INSTDIR"
      StrCpy $NexusStrict 1
      Call ${un}NexusCheckTree
      Call ${un}CheckComplete
      StrCpy $0 "$INSTDIR\install-manifest.txt"
      Call ${un}NexusHash
      ${If} $NexusBad != ""
      ${OrIf} $1 != $NexusNewDigest
        ; With nothing to restore, an altered list leaves the files unproven.
        ${IfNot} ${FileExists} "${NEXUS_OLD}\*.*"
        ${AndIf} $1 != $NexusNewDigest
          ${If} $NexusOldDigest != ""
          ${OrIf} $1 != ""
            !insertmacro NexusFail 3 "Nothing was changed: the installed file list is damaged or cannot be read. Close any program using it, or move this folder away, then try again.$\r$\n$INSTDIR"
          ${EndIf}
        ${EndIf}
        ; Give it the staging name again: the previous version comes back, or a
        ; first install is discarded. An upgrade that has lost ".old" keeps the
        ; only copy there is, and Setup repairs it.
        ${If} ${FileExists} "${NEXUS_OLD}\*.*"
        ${OrIf} $NexusOldDigest == ""
          StrCpy $0 "$INSTDIR"
          StrCpy $1 "${NEXUS_NEW}"
          Call ${un}NexusRename
          ${If} $R0 != 1
            !insertmacro NexusFail 4 "Close any program using this folder and try again.$\r$\n$INSTDIR"
          ${EndIf}
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ${If} ${FileExists} "${NEXUS_NEW}"
    ${OrIfNot} ${FileExists} "$INSTDIR"
      ; The new payload never took the live name: discard it.
      StrCpy $0 "extract"
      Call ${un}NexusSetPhase
      StrCpy $NexusPhase "extract"
    ${EndIf}
  ${EndIf}

  ${If} $NexusPhase == "extract"
    ${If} ${FileExists} "${NEXUS_OLD}\*.*"
      ${If} ${FileExists} "$INSTDIR"
        !insertmacro NexusFail 3 "Nothing was changed: both of these exist. Move one away and try again.$\r$\n$INSTDIR$\r$\n${NEXUS_OLD}"
      ${EndIf}
      StrCpy $0 "${NEXUS_OLD}"
      StrCpy $1 "$INSTDIR"
      Call ${un}NexusRename
      ${If} $R0 != 1
        !insertmacro NexusFail 4 "The previous version could not be put back. Close any program using it and try again.$\r$\n${NEXUS_OLD}"
      ${EndIf}
    ${EndIf}
    ${If} $NexusOldDigest != ""
      Call ${un}NexusRegisterPrevious
    ${ElseIfNot} ${FileExists} "$INSTDIR"
      ; A first install that is given up leaves no entry behind.
      Call ${un}NexusReadRegistration
      ${If} $R2 != "foreign"
        DeleteRegKey HKCU "${UNINSTKEY}"
      ${EndIf}
    ${EndIf}
    ${If} ${FileExists} "${NEXUS_NEW}\*.*"
      StrCpy $NexusRoot "${NEXUS_NEW}"
      Call ${un}RemoveByManifest
      ${If} ${FileExists} "${NEXUS_NEW}"
        !insertmacro NexusFail 4 "Close any program using this folder and try again.$\r$\n${NEXUS_NEW}"
      ${EndIf}
    ${EndIf}
    Call ${un}NexusEndTransaction
    Return
  ${EndIf}

  ${If} $NexusPhase == "swap"
    Call ${un}NexusReadRegistration
    ${If} $R2 == "foreign"
      !insertmacro NexusFail 3 "Another program owns the $\"${PRODUCTNAME}$\" uninstall entry, so Setup left it alone."
    ${EndIf}
    Call ${un}NexusRegister
    ${If} ${Errors}
      !insertmacro NexusFail 4 "The installed version could not be registered. Run Setup again."
    ${EndIf}
    !if "${un}" == ""
      Call CreateOrUpdateStartMenuShortcut
      ${If} $PassiveMode = 1
      ${OrIf} ${Silent}
        Call CreateOrUpdateDesktopShortcut
      ${EndIf}
    !endif
    StrCpy $0 "committed"
    Call ${un}NexusSetPhase
  ${ElseIf} ${FileExists} "${NEXUS_NEW}"
    !insertmacro NexusFail 3 "Nothing was changed: Setup did not create this folder.$\r$\n${NEXUS_NEW}"
  ${EndIf}
  Call ${un}NexusRetireOld
  ${If} $NexusBad != ""
    !if "${un}" == ""
      !insertmacro NexusFail 4 "The previous version could not be removed. Close any program using it, or move the folder ${NEXUS_OLD} away, then try again.$\r$\n$NexusBad"
    !else
      ; The record stays for Setup. The working version can still be removed.
      DetailPrint "Kept ${NEXUS_OLD}: it could not be removed."
      Return
    !endif
  ${EndIf}
  Call ${un}NexusEndTransaction
FunctionEnd

; A live directory without its list is taken over only when it holds nothing, or
; only the uninstaller that could not delete itself.
Function ${un}NexusClearRemnant
  FindFirst $R0 $9 "$INSTDIR\*.*"
  StrCmp $9 "" foreign
  item:
    StrCmp $9 "" remnant
    StrCmp $9 "." skip
    StrCmp $9 ".." skip
    StrCmp $9 "uninstall.exe" 0 foreign
    ReadRegStr $1 HKCU "${MANUPRODUCTKEY}" ""
    StrCmp $1 "$INSTDIR" 0 foreign
  skip:
    FindNext $R0 $9
    Goto item
  foreign:
    !insertmacro NexusFail 3 "Nothing was changed: this folder was not installed by this Setup.$\r$\n$INSTDIR"
  remnant:
  FindClose $R0
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  !if "${un}" == ""
    ${If} ${FileExists} "$INSTDIR"
      !insertmacro NexusFail 4 "Close any program using this folder and try again.$\r$\n$INSTDIR"
    ${EndIf}
  !endif
FunctionEnd

; Refuses unless the live directory is absent or an install of ours. Setup also
; refuses anything added to it; uninstall leaves added files where they are.
; $NexusOwned = 1 when there is a payload, with its list loaded.
Function ${un}CheckOwnedInstall
  StrCpy $NexusOwned 0
  StrCpy $NexusOwnedVersion ""
  StrCpy $NexusOldDigest ""
  Call ${un}NexusCheckLocations
  Call ${un}NexusReadRegistration
  ${If} $R2 == "foreign"
    !insertmacro NexusFail 3 "Another program owns the $\"${PRODUCTNAME}$\" uninstall entry, so nothing was changed."
  ${EndIf}
  ${IfNot} ${FileExists} "$INSTDIR"
    Return
  ${EndIf}
  ${IfNot} ${FileExists} "$INSTDIR\install-manifest.txt"
    Call ${un}NexusClearRemnant
    Return
  ${EndIf}
  ${If} $R2 != "ours"
    !insertmacro NexusFail 3 "Nothing was changed: this folder was not installed by this Setup.$\r$\n$INSTDIR"
  ${EndIf}
  ReadRegStr $3 HKCU "${UNINSTKEY}" "ManifestSha256"
  StrCpy $NexusOldDigest $3
  StrCpy $0 "$INSTDIR\install-manifest.txt"
  Call ${un}NexusOpenList
  StrCpy $NexusRoot "$INSTDIR"
  !if "${un}" == ""
    StrCpy $NexusStrict 1
  !else
    StrCpy $NexusStrict 0
  !endif
  Call ${un}NexusCheckTree
  StrCpy $NexusOwned 1
  !if "${un}" == ""
    ReadRegStr $NexusOwnedVersion HKCU "${UNINSTKEY}" "DisplayVersion"
    StrCpy $0 $NexusOwnedVersion
    Call NexusValidVersion
    ${If} $1 != 1
      !insertmacro NexusFail 3 "Nothing was changed: the installed version cannot be read."
    ${EndIf}
    nsis_tauri_utils::SemverCompare "${VERSION}" $NexusOwnedVersion
    Pop $0
    ${If} $0 == "-1"
      !insertmacro NexusFail 3 "Version $NexusOwnedVersion is installed, which is newer than ${VERSION}. Setup does not downgrade."
    ${EndIf}
  !endif
FunctionEnd

!macroend

!insertmacro NexusShared ""
!insertmacro NexusShared "un."

; $0 = version. $1 = 1 if it is X.Y.Z. SemverCompare would take anything else to
; be older than every version.
Function NexusValidVersion
  StrCpy $1 0
  StrCpy $2 "0123456789."
  System::Call 'shlwapi::StrSpnW(w r0, w r2) i .r3'
  StrLen $4 $0
  IntCmp $3 $4 0 done done
  StrCpy $2 ".$0."
  StrCpy $3 ".."
  System::Call 'shlwapi::StrStrW(w r2, w r3) p .r4'
  IntCmp $4 0 0 done done
  StrCpy $3 0
  StrCpy $4 0
  char:
    StrCpy $2 $0 1 $3
    StrCmp $2 "" counted
    StrCmp $2 "." 0 +2
    IntOp $4 $4 + 1
    IntOp $3 $3 + 1
    Goto char
  counted:
  IntCmp $4 2 0 done done
  StrCpy $1 1
  done:
FunctionEnd

; $0 = a file just written. The lists must survive a power cut as the phase does.
Function NexusFlush
  ; A copy of a read-only list could be neither flushed nor removed later.
  SetFileAttributes $0 NORMAL
  System::Call 'kernel32::CreateFileW(w r0, i 0x40000000, i 3, p 0, i 3, i 0x80, p 0) i .r2'
  ${If} $2 <> -1
    System::Call 'kernel32::FlushFileBuffers(i r2) i .r3'
    System::Call 'kernel32::CloseHandle(i r2)'
    ${If} $3 <> 0
      Return
    ${EndIf}
  ${EndIf}
  !insertmacro NexusFail 4 "Setup could not write beside $INSTDIR."
FunctionEnd

; Records what this run is about to do, before anything is made beside the live
; directory. RecoverInterrupted has already cleared any earlier record.
Function NexusBeginTransaction
  ${If} ${FileExists} "${NEXUS_NEW}"
  ${OrIf} ${FileExists} "${NEXUS_OLD}"
    !insertmacro NexusFail 3 "Nothing was changed: Setup did not create these folders.$\r$\n${NEXUS_NEW}$\r$\n${NEXUS_OLD}"
  ${EndIf}
  ${If} ${FileExists} "${NEXUS_SETUP}\new.manifest"
  ${OrIf} ${FileExists} "${NEXUS_SETUP}\old.manifest"
    !insertmacro NexusFail 3 "Nothing was changed: files are in the way. Move this folder away and try again.$\r$\n${NEXUS_SETUP}"
  ${EndIf}
  StrCpy $0 "$PLUGINSDIR\nexus-new-manifest.txt"
  Call NexusHash
  ${If} $1 == ""
    !insertmacro NexusFail 4 "Setup could not read its file list."
  ${EndIf}
  StrCpy $NexusNewDigest $1
  StrCpy $NexusNewVersion "${VERSION}"
  ; The values come first: they are what shows that the lists below are ours.
  ClearErrors
  WriteRegStr HKCU "${NEXUS_TXKEY}" "NewVersion" "${VERSION}"
  WriteRegStr HKCU "${NEXUS_TXKEY}" "OldVersion" "$NexusOwnedVersion"
  WriteRegStr HKCU "${NEXUS_TXKEY}" "NewDigest" "$NexusNewDigest"
  WriteRegStr HKCU "${NEXUS_TXKEY}" "OldDigest" "$NexusOldDigest"
  ${If} ${Errors}
    !insertmacro NexusFail 4 "Setup could not record its progress."
  ${EndIf}
  System::Call 'advapi32::RegFlushKey(p 0x80000001)'
  CreateDirectory "${NEXUS_SETUP}"
  StrCpy $1 "${NEXUS_SETUP}\new.manifest"
  System::Call 'kernel32::CopyFileW(w r0, w r1, i 1) i .r2'
  ${If} $2 = 0
    !insertmacro NexusFail 4 "Setup could not write beside $INSTDIR."
  ${EndIf}
  StrCpy $0 $1
  Call NexusFlush
  ${If} $NexusOldDigest != ""
    StrCpy $0 "$INSTDIR\install-manifest.txt"
    StrCpy $1 "${NEXUS_SETUP}\old.manifest"
    System::Call 'kernel32::CopyFileW(w r0, w r1, i 1) i .r2'
    ${If} $2 = 0
      !insertmacro NexusFail 4 "Setup could not write beside $INSTDIR."
    ${EndIf}
    StrCpy $0 $1
    Call NexusFlush
  ${EndIf}
  StrCpy $0 "extract"
  Call NexusSetPhase
FunctionEnd

; Gives up on the new payload. Setting the phase back first makes this the same
; path the next run takes after an interruption.
Function NexusAbandon
  StrCpy $0 "extract"
  Call NexusSetPhase
  Call RecoverInterrupted
  !insertmacro NexusFail 4 "${PRODUCTNAME} was not installed or updated, and any previous version is unchanged. Close any program using $INSTDIR and try again."
FunctionEnd

Function SwapPayload
  ; Setup may have been started from inside the live directory.
  SetOutPath "$TEMP"
  StrCpy $0 "swap"
  Call NexusSetPhase
  ${If} $NexusOldDigest != ""
    StrCpy $0 "$INSTDIR"
    StrCpy $1 "${NEXUS_OLD}"
    Call NexusRename
    ${If} $R0 != 1
      Call NexusAbandon
    ${EndIf}
  ${EndIf}
  StrCpy $0 "${NEXUS_NEW}"
  StrCpy $1 "$INSTDIR"
  Call NexusRename
  ${If} $R0 != 1
    Call NexusAbandon
  ${EndIf}
FunctionEnd
