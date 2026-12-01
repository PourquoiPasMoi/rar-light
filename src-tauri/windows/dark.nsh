; Dark installer, in the colours of RAR Light's dark theme.
;
; The standard installer pages are drawn by Windows in light colours. This file
; paints them dark: the title bar, the page backgrounds, the text, the buttons,
; the folder box, the progress bar and the list of installed files.
;
; How it reaches every page:
;  - the outer window is painted once when it opens (GUIINIT);
;  - each standard page calls MUI_PAGE_FUNCTION_CUSTOM SHOW once its controls
;    exist, so that macro is replaced by one that also paints the page;
;  - the "already installed" page is built by hand and calls ${NSD_SetFocus}
;    right before it is shown, so that macro paints its page too.

!define RL_BG    "141415"
!define RL_HEAD  "19191B"
!define RL_LINE  "2C2C2F"
!define RL_TEXT  "EDEDED"
!define RL_MUTED "85858B"
!define RL_FIELD "232325"
; Windows wants colours as 0xBBGGRR.
!define RL_ACCENT_BGR 0x86A33D
!define RL_FIELD_BGR  0x252323

!define MUI_BGCOLOR "${RL_HEAD}"
!define MUI_TEXTCOLOR "${RL_TEXT}"
!define MUI_INSTFILESPAGE_COLORS "${RL_TEXT} ${RL_BG}"
!define MUI_DIRECTORYPAGE_BGCOLOR "${RL_FIELD}"
!define MUI_DIRECTORYPAGE_TEXTCOLOR "${RL_TEXT}"
!define MUI_CUSTOMFUNCTION_GUIINIT RLDarkWindow
!define MUI_CUSTOMFUNCTION_UNGUIINIT un.RLDarkWindow

!macroundef MUI_PAGE_FUNCTION_CUSTOM
!macro MUI_PAGE_FUNCTION_CUSTOM TYPE
  !ifdef MUI_PAGE_CUSTOMFUNCTION_${TYPE}
    Call "${MUI_PAGE_CUSTOMFUNCTION_${TYPE}}"
    !undef MUI_PAGE_CUSTOMFUNCTION_${TYPE}
  !endif
  !if "${TYPE}" == "SHOW"
    Call ${MUI_PAGE_UNINSTALLER_FUNCPREFIX}RLDarkPage
  !endif
!macroend

!undef NSD_SetFocus
!define NSD_SetFocus `!insertmacro RL_NSD_SetFocus `
!macro RL_NSD_SetFocus HWND
  !ifdef __UNINSTALL__
    Call un.RLDarkPage
  !else
    Call RLDarkPage
  !endif
  System::Call "user32::SetFocus(p${HWND})"
!macroend

; 1 when Windows has dark check boxes and radio buttons (build 26100 and later).
Var RLDarkControls

; Paints the control in $1. Uses $2 and $3.
!macro RL_DARK_CONTROL
  System::Call 'user32::GetClassNameW(p r1, w .r2, i 64)'
  StrCmp $2 "Static" rl_static
  StrCmp $2 "Button" rl_button
  StrCmp $2 "Edit" rl_edit
  StrCmp $2 "SysListView32" rl_list
  StrCmp $2 "msctls_progress32" rl_progress
  Goto rl_done
  rl_static:
    SetCtlColors $1 ${RL_TEXT} transparent
    Goto rl_done
  rl_button:
    System::Call 'user32::GetWindowLongW(p r1, i -16) i .r3'
    IntOp $3 $3 & 0xF
    IntCmp $3 1 rl_push rl_push ; 0 and 1 are push buttons
    ; Check boxes, radio buttons and group boxes. Windows 11 24H2 and later
    ; have a dark style for them; older Windows draws their text black
    ; whatever colour is asked for, so there they are drawn unthemed.
    StrCmp $RLDarkControls 1 0 rl_classic
    System::Call 'uxtheme::SetWindowTheme(p r1, w "DarkMode_DarkTheme", p 0)'
    Goto rl_boxcolors
  rl_classic:
    System::Call 'uxtheme::SetWindowTheme(p r1, w " ", w " ")'
  rl_boxcolors:
    SetCtlColors $1 ${RL_TEXT} ${RL_BG}
    Goto rl_done
  rl_push:
    System::Call 'uxtheme::SetWindowTheme(p r1, w "DarkMode_Explorer", p 0)'
    Goto rl_done
  rl_edit:
    System::Call 'uxtheme::SetWindowTheme(p r1, w "DarkMode_CFD", p 0)'
    SetCtlColors $1 ${RL_TEXT} ${RL_FIELD}
    Goto rl_done
  rl_list:
    System::Call 'uxtheme::SetWindowTheme(p r1, w "DarkMode_Explorer", p 0)'
    Goto rl_done
  rl_progress:
    System::Call 'uxtheme::SetWindowTheme(p r1, w " ", w " ")'
    SendMessage $1 0x0409 0 ${RL_ACCENT_BGR} ; PBM_SETBARCOLOR
    SendMessage $1 0x2001 0 ${RL_FIELD_BGR}  ; PBM_SETBKCOLOR
  rl_done:
!macroend

; The parts of the outer window around the pages: buttons, the two lines and
; the "RAR Light" text at the bottom. Leaving a full-window page (welcome,
; finish) shows some of them again, so this runs for every page.
!macro RL_DARK_OUTER FN
  Push $0
  Push $1
  Push $2
  Push $3
  StrCpy $1 0
  rl_win_loop:
    FindWindow $1 "" "" $HWNDPARENT $1
    StrCmp $1 0 rl_win_end
    System::Call 'user32::GetDlgCtrlID(p r1) i .r0'
    ; The header is painted by the installer itself; pages are done separately.
    IntCmp $0 1034 rl_win_loop
    IntCmp $0 1037 rl_win_loop
    IntCmp $0 1038 rl_win_loop
    IntCmp $0 1039 rl_win_loop
    IntCmp $0 1028 rl_win_brand
    IntCmp $0 1256 rl_win_hide
    IntCmp $0 1035 rl_win_line
    IntCmp $0 1036 rl_win_line
    IntCmp $0 1045 rl_win_line
    System::Call 'user32::GetClassNameW(p r1, w .r2, i 64)'
    StrCmp $2 "#32770" rl_win_loop
    Call ${FN}
    Goto rl_win_loop
  rl_win_brand: ; drawn greyed out (disabled) by default, which ignores colours
    EnableWindow $1 1
    SetCtlColors $1 ${RL_MUTED} ${RL_BG}
    Goto rl_win_loop
  rl_win_hide: ; second copy of the bottom text, used for the embossed look
    ShowWindow $1 0
    Goto rl_win_loop
  rl_win_line: ; etched lines: drop the white edge, fill with a quiet grey
    System::Call 'user32::GetWindowLongW(p r1, i -16) i .r3'
    IntOp $3 $3 & 0xFFFFFFE0
    System::Call 'user32::SetWindowLongW(p r1, i -16, i r3)'
    System::Call 'user32::SetWindowLongW(p r1, i -20, i 0)'
    System::Call 'user32::SetWindowPos(p r1, p 0, i 0, i 0, i 0, i 0, i 0x37)'
    SetCtlColors $1 ${RL_LINE} ${RL_LINE}
    System::Call 'user32::InvalidateRect(p r1, p 0, i 1)'
    Goto rl_win_loop
  rl_win_end:
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

!macro RL_DARK_PAGE FN
  Push $0
  Push $1
  Push $2
  Push $3
  ; Every page dialog in the window (full-window pages add a second one).
  StrCpy $0 0
  rl_dialog_loop:
    FindWindow $0 "#32770" "" $HWNDPARENT $0
    StrCmp $0 0 rl_page_end
    SetCtlColors $0 ${RL_TEXT} ${RL_BG}
    StrCpy $1 0
    rl_page_loop:
      FindWindow $1 "" "" $0 $1
      StrCmp $1 0 rl_dialog_loop
      Call ${FN}
      Goto rl_page_loop
  rl_page_end:
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

!macro RL_DARK_FUNCTIONS UN
  Function ${UN}RLDarkControl
    !insertmacro RL_DARK_CONTROL
  FunctionEnd
  Function ${UN}RLDarkOuter
    !insertmacro RL_DARK_OUTER ${UN}RLDarkControl
  FunctionEnd
  Function ${UN}RLDarkWindow
    ; Dark title bar (DWMWA_USE_IMMERSIVE_DARK_MODE).
    System::Call 'dwmapi::DwmSetWindowAttribute(p $HWNDPARENT, i 20, *i 1, i 4)'
    SetCtlColors $HWNDPARENT ${RL_TEXT} ${RL_BG}
    Push $0
    ReadRegStr $0 HKLM "SOFTWARE\Microsoft\Windows NT\CurrentVersion" "CurrentBuildNumber"
    StrCpy $RLDarkControls 0
    IntCmp $0 26100 0 +2 0
      StrCpy $RLDarkControls 1
    Pop $0
    Call ${UN}RLDarkOuter
  FunctionEnd
  Function ${UN}RLDarkPage
    Call ${UN}RLDarkOuter
    !insertmacro RL_DARK_PAGE ${UN}RLDarkControl
  FunctionEnd
!macroend
!insertmacro RL_DARK_FUNCTIONS ""
!insertmacro RL_DARK_FUNCTIONS "un."
