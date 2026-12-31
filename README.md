# Mantis Toolbox

Herramientas de consola para el trabajo diario con Mantis: bases de clientes y armado de versiones. Antes se llamaba «Herramientas Mantis / ActualizadorBases»; si junto al exe hay un `ActualizadorBases.toml`, se sigue leyendo y se guarda como `MantisToolbox.toml`.

## Mantis Toolbox

Herramienta en Rust (`mantis-toolbox/`) para:

- **Restaurar bases**
  - Clientes desde Dropbox: se marcan uno o varios clientes de la lista (con espacio) o se ingresa el número a mano (varios: `21,47`); de cada uno busca el último backup de `Mantis_Comun_NNNN` y de cada `Mantis_ContAgro_NNNN_EEEE`, lo copia a `C:\Bases Clientes\NNNN`, lo descomprime y lo restaura.
  - Bases desde una carpeta local: se marcan uno o varios backups de la lista (con espacio); por el nombre del archivo detecta si es Comun o ContAgro, el cliente y el número de ContAgro.
  - Reconoce backups `.zip`, `.bck`, `.bak` y sin extensión, con fecha opcional al principio o al final (por ejemplo, `20261127_041121_Mantis_Contagro_0170_0004`).
  - Reconoce también el backup completo que genera Mantis (`<Razón social>_NNNN__Bck_AAAAMMDD_HHMMSS.zip`), que trae varias bases adentro: se elige si restaurar todas (por defecto) o una sola.
  - Si se restauran varias y una falla, sigue con las demás y al final informa cuáles fallaron (código de salida 1).
  - Antes de copiar o descomprimir controla que haya espacio en el disco.
  - **Liberar espacio** (o `--limpiar`): borra de la carpeta de backups los que ya están descomprimidos y cuyo ZIP sigue al lado, después de comprobar que el ZIP trae el mismo contenido. Los ZIP nunca se borran.
  - **Vaciar la carpeta de backups** (en Configuración): borra todo su contenido, también los ZIP, previa confirmación. No permite vaciar una carpeta que contenga (o esté dentro de) Dropbox o el código fuente, ni una que contenga otra carpeta configurada.
- **Actualizar bases** con el último script acumulado de `MantisNet.Databases`: todas las bases del servidor, todas las de un cliente o una sola. Saltea las que ya están al día y recrea las vistas de la Comun en las ContAgro. Si el script termina pero la base no llega a la versión esperada, lo informa como error.
- **Configuración** (`MantisToolbox.toml` junto al exe): rutas, servidor SQL y autenticación Windows o SQL (contraseña cifrada con DPAPI). Si la solución de Win o el csproj de Web configurados no existen, se buscan en la carpeta de desarrollo que contiene a la de scripts (`MantisNet.Databases`).

El detalle de uso, menús y parámetros está en [README.txt](README.txt).

## Armado de versiones Win

Módulo de la misma herramienta (menú **Armado de versiones Win**, o `MantisToolbox win ...` por consola) que automatiza el armado de `Version Minor.Build.Revision.zip` de Mantis Win.

**Procedimiento que replica** (verificado contra `Version 59.2052.1.zip` y `MantisNet.Databases`):

1. Se parte del ZIP de la versión anterior y se extrae en una carpeta de trabajo (conserva DLL externas, plantillas y ejecutables no compilados). El ZIP original no se toca.
2. Se actualiza `AssemblyVersion` / `AssemblyFileVersion` en `Mantis/Properties/AssemblyInfo.cs` (único archivo con la versión; con respaldo y restauración si algo falla; sin commits).
3. Se generan los acumulativos SQL: `acumulado(N) = acumulado anterior - cierre + incremental(N) [+ cierre]`. ContAgro cierra con `exec sp_UpdateStatistics`; Comun no. UTF-8, CRLF, una línea en blanco entre piezas.
4. Rebuild Release de `Mantis.sln` con Visual Studio 2008 (`devenv.com /Rebuild Release /Out <log>`), validando código de salida, resumen del log y fechas de los binarios.
5. Se reemplazan solo los 12 binarios propios (`Mantis.exe`, `MantisPdfGen.exe`, `Commons`, `MantisAFIP`, `MantisComun`, `MantisComunWin`, `MantisContagro`, `MantisContagroWin`, `MantisFrameWorK`, `Resources`, `Mantis.XmlSerializers`, `MantisAFIP.XmlSerializers`) y los SQL como `Actualizacion.dll` / `ActualizacionComun.dll` (son scripts, no ensamblados; se copian byte a byte).
6. Se valida (archivos requeridos, versión de `Mantis.exe`, SQL idénticos a su origen, sin archivos sensibles, comparación con el ZIP anterior) y se genera el ZIP plano, primero en una carpeta temporal.
7. **Subir a Dropbox**: el menú pregunta «¿Subir a Dropbox?» (por defecto no); copia el ZIP a la carpeta de versiones anteriores, verifica el SHA-256 y no pisa uno existente con otro contenido.
8. **Commit SVN** de `AssemblyInfo.cs` y de los acumulativos de la versión (agrega a SVN el `Actualizacion_N` nuevo con su contenido). Pregunta antes y permite editar el mensaje. Usa `svn.exe` si existe (PATH, TortoiseSVN, SlikSvn o la ruta configurada); si solo está TortoiseSVN, abre su diálogo de commit con el mensaje cargado.

La versión es `Comun.ContAgro.Revisión` (ej. `59.2052.2`, como el nombre del ZIP): número de Comun (`GEN_VERSIONCOMUN`), número de ContAgro y número de armado. La herramienta propone la siguiente y permite cambiarla; el resumen se confirma antes de modificar nada.

**Consola** (no interactiva, no espera teclas; sin `--si` no modifica nada):

```powershell
MantisToolbox win --sugerir
MantisToolbox win --completo --dry-run
MantisToolbox win --completo --version 59.2053.1 --si
MantisToolbox win --pasos versionado,sql-contagro,compilar,empaquetar --si
```

En consola, subir a Dropbox y el commit SVN solo se hacen si se piden (`--dropbox`, `--svn`, con `--si`; mensaje con `--mensaje-svn`), aunque se use `--completo`.

Pasos: `preparar, versionado, sql-comun, sql-contagro, compilar, binarios, scripts, validar, zip, dropbox, svn`. Códigos de salida: 0 correcto, 1 falló una etapa, 2 uso/dependencias/falta de confirmación, 3 validación bloqueante. `--dry-run` muestra todo lo previsto sin escribir ni compilar. `--reemplazar` autoriza a pisar la carpeta de trabajo, acumulados inválidos o un ZIP existente. `--sugerir` solo muestra la versión propuesta y lo detectado (Win y Web), sin modificar nada.

**Configuración**: sección `[winforms]` de `MantisToolbox.toml` (solución, devenv.exe, build, databases, ZIP anteriores, destino y svn.exe), editable desde Configuración.

**Limitaciones**
- Nunca ejecuta SQL contra una base. Dropbox y SVN solo se tocan con confirmación expresa.
- Con TortoiseSVN sin `svn.exe` el commit pasa por su diálogo y la herramienta no puede verificar que se haya hecho.
- Los acumulados históricos tienen una cantidad variable de líneas en blanco entre piezas (edición manual): la regla se reproduce byte a byte en 3/3 de los últimos (2050-2052) y en 118/153 desde 2052 hacia atrás hasta 1900; el resto difiere en blancos o en retoques manuales.
- `Mantis.application` y `Mantis.exe.manifest` del ZIP no se actualizan (no hay evidencia de que se regeneren en cada versión).
- No hay evidencia de que alguna vez se hayan eliminado archivos del ZIP anterior; la herramienta solo avisa si alguno desaparece.
- La compilación real con VS 2008 no se probó automáticamente.
- Al subir una versión Win a Dropbox, la anterior pasa a `[winforms] anteriores` (`C:\mantis\versiones\anteriores\win`, una sola; `conservar_anterior = false` la elimina). Si en Dropbox había varias versiones viejas, las demás se eliminan sin respaldo (la confirmación lo dice). La carpeta de respaldo no puede ser la de Dropbox, y en ella solo se borran ZIP con el mismo formato de nombre.
- `NCalc.dll` (de `Evaluant.Calculator`) no se reemplaza: se conserva la del ZIP anterior (se compila a `build` pero no está entre los 12 binarios propios). Si cambia ese proyecto, hay que revisarlo a mano.
- Los binarios de `build` solo se aceptan si se compilaron en la misma corrida o si `Mantis.exe` coincide con `Mantis\obj\Release\Mantis.exe` y `MantisPdfGen.exe` con su `bin\Release`; el PostBuild copia también en Debug, así que no se distingue Debug de Release.
- `[winforms] databases` y `versiones_anteriores` siguen a `scripts` y `dropbox` (y a `MANTIS_SCRIPTS` / `MANTIS_DROPBOX`) mientras no se fijen en `[winforms]`.

## Armado de versiones Web

Menú **Armado de versiones Web**, o `MantisToolbox web ...` por consola. Arma `MantisWeb M.B.R.zip` (ej. `MantisWeb 59.2052.2.zip`) con `dotnet publish -c Release` de `MantisWeb.csproj`, que ya compila Vue, FormatMigrator y el Chromium de Playwright.

1. **Verificar:** `dotnet`, `node` y `npm`; avisa si la copia de trabajo SVN tiene cambios sin commitear (se publica lo que hay en disco); corta si falta el acumulativo de la versión o no es válido.
2. **Restaurar:** `dotnet restore`; `npm ci` solo si falta `node_modules` o cambió `package-lock.json`.
3. **Versión:** cambia `<Version>` del csproj (con respaldo y rollback si algo falla).
4. **Publicar:** deja en `desarrollo\build` los acumulativos de la versión como `ActualizacionComun.dll` y `Actualizacion.dll` (si hay otros, los reemplaza y guarda respaldo), porque el csproj los incluye y falla si no corresponden; después, `dotnet publish -c Release -o <carpeta de trabajo>`; el log queda en `logs\`.
5. **Validar:** versión de `MantisWeb.dll`, archivos clave (incluye `wwwroot\vue\index.html`) y que no viajen `appsettings.json`, `.pfx`, `.bak` ni `node_modules`.
6. **ZIP:** deflate (nivel configurable) sin recomprimir lo ya comprimido (`.gz`, `.br`, `.png`…); se prueba la integridad y se calcula el SHA-256.
7. **Dropbox (opcional):** copia el ZIP a `00B - Actualizacion Mantis Web`, verifica el hash y saca de ahí la versión anterior: queda en `C:\mantis\versiones\anteriores\web` (se guarda **una sola**; con `conservar_anterior = false` se elimina).
8. **SVN (opcional):** commit del csproj con `svn.exe`.

La versión es `Comun.ContAgro.Revisión`, igual que en Win, pero la **Revisión de Web es independiente** de la de Win (se cuenta con los ZIP `MantisWeb ...` de su carpeta de Dropbox). Web no genera acumulativos, pero los lleva: si hay un incremental sin acumulativo, propone la sub-versión, y para incluirlo hay que armar antes esa versión en Win.

```powershell
MantisToolbox web --sugerir
MantisToolbox web --completo --dry-run
MantisToolbox web --zip --version 59.2052.2 --si
MantisToolbox web --completo --version 59.2052.2 --si --dropbox --svn
```

Config (`[web]` en `MantisToolbox.toml`): `proyecto`, `dropbox` (por defecto `00B - Actualizacion Mantis Web` dentro de `dropbox`), `destino` (`C:\mantis\versiones\web`), `anteriores`, `conservar_anterior`, `nivel_zip`, `svn`.

**Limitaciones:** el publish necesita internet (NuGet, Playwright) y unos 3 GB libres; no hay ZIP base, todo se recompila, así que la comparación con el ZIP anterior es solo informativa.

## Compilar

Requiere Rust (toolchain MSVC) en Windows x64.

```powershell
cd mantis-toolbox
cargo build --release
cargo test --release
cargo test --release -- --ignored   # restauración real: crea y borra una base propia en .\MANTIS2019 (o MANTIS_SQL_SERVER)
```

El ejecutable queda en `mantis-toolbox\target\release\MantisToolbox.exe`. Es portable: enlaza el runtime de C de forma estática, así que no necesita el Visual C++ Redistributable.
