; Añadidos al instalador NSIS que genera Tauri (bundle.windows.nsis.installerHooks).
; Opciones propias, que usa installer/: /ESCRITORIO=0 sin acceso directo en el escritorio, /ABRIRSQL=0 sin asociar los .sql.
; Tauri no las trae: su /NS quita también el acceso del menú Inicio, y asocia siempre los archivos.

!define BEAVON_CLASE "Beavon.sql"
Var SqlAnterior ; programa que abría los .sql antes de Beavon

!macro NSIS_HOOK_PREINSTALL
  ; Al reinstalar, Tauri guardaría a la propia Beavon como «programa anterior»: se recuerda el verdadero
  ReadRegStr $SqlAnterior SHCTX "Software\Classes\.sql" ""
  ${If} $SqlAnterior == "${BEAVON_CLASE}"
    ReadRegStr $SqlAnterior SHCTX "Software\Classes\.sql" "${BEAVON_CLASE}_backup"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr SHCTX "Software\Classes\.sql" "${BEAVON_CLASE}_backup" "$SqlAnterior"
  ${GetOptions} $InstallerArgs "/ABRIRSQL=" $R1
  ${If} $R1 == "0"
    !insertmacro BEAVON_SOLTAR_SQL
  ${Else}
    ; Para que salga en «Abrir con» aunque el .sql ya tenga otro programa elegido a mano
    WriteRegStr SHCTX "Software\Classes\.sql\OpenWithProgids" "${BEAVON_CLASE}" ""
    WriteRegStr SHCTX "Software\Classes\${BEAVON_CLASE}\shell\open" "" "Abrir con ${PRODUCTNAME}"
  ${EndIf}
  ; Los .beavon son propios: se asocian siempre, sin opción
  WriteRegStr SHCTX "Software\Classes\Beavon.proyecto\shell\open" "" "Abrir con ${PRODUCTNAME}"
  !insertmacro UPDATEFILEASSOC ; el Explorador pinta los iconos nuevos sin reiniciar

  ${GetOptions} $InstallerArgs "/ESCRITORIO=" $R1
  ${If} $R1 == "0"
    !insertmacro IsShortcutTarget "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $R1
    ${If} $R1 = 1
      Delete "$DESKTOP\${PRODUCTNAME}.lnk"
    ${EndIf}
  ${EndIf}
!macroend

; Devuelve los .sql a quien los abría
!macro BEAVON_SOLTAR_SQL
  !insertmacro APP_UNASSOCIATE "sql" "${BEAVON_CLASE}"
  !insertmacro BEAVON_LIMPIAR_SQL
!macroend

!macro BEAVON_LIMPIAR_SQL
  DeleteRegValue SHCTX "Software\Classes\.sql\OpenWithProgids" "${BEAVON_CLASE}"
  DeleteRegKey /ifempty SHCTX "Software\Classes\.sql\OpenWithProgids"
  DeleteRegValue SHCTX "Software\Classes\.sql" "${BEAVON_CLASE}_backup"
  ReadRegStr $R0 SHCTX "Software\Classes\.sql" ""
  ${If} $R0 == ""
    ; Un valor vacío taparía la asociación general del equipo
    DeleteRegValue SHCTX "Software\Classes\.sql" ""
    DeleteRegKey /ifempty SHCTX "Software\Classes\.sql"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Si los .sql ya son de otro programa, que la desinstalación de Tauri no se los quite
  ReadRegStr $SqlAnterior SHCTX "Software\Classes\.sql" ""
  ${If} $SqlAnterior == "${BEAVON_CLASE}"
    ReadRegStr $SqlAnterior SHCTX "Software\Classes\.sql" "${BEAVON_CLASE}_backup"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  WriteRegStr SHCTX "Software\Classes\.sql" "" "$SqlAnterior"
  !insertmacro BEAVON_LIMPIAR_SQL
  ; Tauri quita Beavon.proyecto pero deja la extensión, y tras reinstalar apuntando a esa clase ya borrada
  DeleteRegKey SHCTX "Software\Classes\.beavon"
  !insertmacro UPDATEFILEASSOC
!macroend
