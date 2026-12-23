HERRAMIENTAS MANTIS
===================

MantisToolbox.exe
---------------------
Al abrirlo pregunta qué hacer:
   1. Restaurar bases                            → submenú A
   2. Actualizar bases del servidor              → submenú B
   3. Armado de versiones Win (ZIP de versión, acumulativos SQL, Dropbox y commit SVN)
   4. Armado de versiones Web (dotnet publish de MantisWeb, ZIP y Dropbox)
   5. Configuración (rutas y conexión a SQL)
   6. Salir

A) Restaurar bases (submenú)

A1) Clientes desde Dropbox (Comun + ContAgro, último backup): elegidos de la lista o ingresando el número
   1. "Elegidos de la lista": lista los clientes que tienen backups en Dropbox; se marcan uno o varios con espacio
      y Enter confirma (Esc vuelve al menú). "Ingresando el número": se escribe el cliente (47 o 0047; varios separados por coma: 21,47).
      Con varios clientes pregunta la ContAgro de cada uno, muestra un solo resumen y pide una sola confirmación;
      después restaura cliente por cliente (si uno falla, sigue con los demás y lo informa al final).
   2. Busca en %USERPROFILE%\Dropbox los backups más recientes de Mantis_Comun_NNNN y de cada Mantis_ContAgro_NNNN_EEEE
      (.zip, .bck, .bak o sin extensión; con fecha al principio o al final del nombre).
      También usa los backups completos <Razón social>_NNNN__Bck_AAAAMMDD_HHMMSS.zip: abre solo el más nuevo
      (si está solo en línea, Dropbox lo descarga) y compite por fecha con los backups sueltos.
   3. Pregunta qué ContAgro restaurar (Enter = 1, 0 = ninguna).
   4. Copia los backups a C:\Bases Clientes\NNNN, los descomprime y restaura Mantis_Comun_NNNN y Mantis_ContAgro_NNNN_EEEE
      (si ya existen se reemplazan; si ya estaban copiados no se vuelven a bajar).
   5. Actualiza las bases restauradas (ver "Actualización") y recrea en la ContAgro las vistas de la Comun.

A2) Bases desde la carpeta local
   Usa la "Carpeta de bases locales" de Configuración (si no está cargada, ofrece abrir la configuración).
   1. Busca en esa carpeta (y subcarpetas) los backups sin extensión o .zip/.bck/.bak con nombre de Mantis y los lista:
        Cliente 0047  ContAgro 2   23/11/2026 00:00   9.75 MiB  0047\Mantis_ContAgro_0047_0002_20261123_000002.zip
      Se marcan uno o varios con espacio y Enter confirma (Esc vuelve al menú). Se restauran de a una, por cliente y la Comun primero,
      cada una con su confirmación; si una falla, sigue con las demás y lo informa al final. No se pueden marcar dos backups de la misma base.
   2. Por el nombre sabe a qué base va:
        ...Mantis_Comun_NNNN...        → Mantis_Comun_NNNN
        ...Mantis_ContAgro_NNNN_EEEE... → Mantis_ContAgro_NNNN_EEEE  (EEEE = número de ContAgro)
      Los archivos con otro nombre se ignoran (se avisa cuántos).
      Los backups completos de Mantis (<Razón social>_NNNN__Bck_AAAAMMDD_HHMMSS.zip) aparecen como
      "Backup completo": al elegirlo muestra qué bases trae (Comun, ContAgro N...) y pregunta si
      restaurar todas (opción por defecto) o una sola (con --si o sin terminal, todas). Se restauran de a una, la Comun primero.
   3. Muestra el resumen (si la base existe se reemplaza), pide confirmación, copia el backup a
      C:\Bases Clientes\NNNN si hace falta, lo descomprime y lo restaura.
   4. Control: antes de restaurar lee qué base trae el backup por dentro. Si el nombre dice Comun y adentro
      hay una ContAgro (o al revés) avisa y no restaura salvo que lo confirmes.
   5. Actualización con el último script, según Configuración → "Actualizar al restaurar local":
        - preguntar  (por defecto): en el resumen pregunta "¿Actualizar ... con el último script?" (Enter = sí).
                                    Con --si no pregunta y actualiza.
        - automático: actualiza siempre sin preguntar.
      --sin-actualizar la saltea en cualquier caso.
      Siempre (actualice o no) recrea las vistas: si es una Comun, en las ContAgro de ese cliente;
      si es una ContAgro, sus vistas de la Comun.

A3) Liberar espacio
   Lista los backups ya descomprimidos de C:\Bases Clientes cuyo ZIP sigue al lado y, si confirmás, los borra.
   Antes de borrar cada uno comprueba que el ZIP esté sano y traiga el mismo contenido. Los ZIP y los backups sin ZIP se conservan.

B) Actualizar bases del servidor (submenú)
   Siempre muestra las bases elegidas con su versión actual y la objetivo (ej: v1995 → v2043 / v59 al día),
   pide confirmación, actualiza (Comun primero) y saltea las que ya están al día. Recrea las vistas de la
   Comun en cada ContAgro que se actualizó o cuya Comun se actualizó.

   B1) Todas las bases del servidor   (reemplaza a ActualizarMantisComun.bat / ActualizarMantisContagro.bat)
   B2) Todas las bases de un cliente  Lista los clientes que tienen bases en el servidor
                                      (ej: "Cliente 0047   1 Comun + 1 ContAgro   (1 para actualizar)");
                                      escribí para filtrar y elegí uno.
   B3) Una sola base                  Primero elegís el cliente de la misma lista y después la base de ese
                                      cliente. Si es una Comun, también se recrean las vistas en las ContAgro
                                      de ese cliente (aunque no se les corra el script).

Actualización
   Usa el último ActualizacionComun.sql (para la Comun) y el último Actualizacion.sql (para la ContAgro) de
   C:\mantis\desarrollo\MantisNet.Databases: la carpeta de número más alto que tenga el script acumulado.
   Si la base ya está en esa versión o una mayor (GEN_VERSIONCOMUN / Gen_Version), se saltea.
   Si el script termina pero la base no llegó a esa versión, se informa como error.
   Si un script falla se informa archivo, lote y línea del error y se sigue con las demás bases.

Configuración (opción 5 del menú, o MantisToolbox.exe --config)
   Permite cambiar y guardar:
     - Carpeta de Dropbox              (por defecto %USERPROFILE%\Dropbox)
     - Carpeta donde copiar backups    (por defecto C:\Bases Clientes)
     - Carpeta de bases locales        (para "Restaurar una base desde la carpeta local"; sin valor por defecto)
     - Carpeta de scripts              (por defecto C:\mantis\desarrollo\MantisNet.Databases)
     - Actualizar al restaurar local   preguntar (por defecto) o automático
     - Servidor SQL                   (por defecto .\MANTIS2019 = instancia local de este equipo)
     - Autenticación: Windows (usuario actual) o SQL Server (usuario y contraseña)
   Tiene "Probar conexión" y "Restablecer valores por defecto".
   "Vaciar la carpeta de backups copiados" muestra lo que hay en ella y, si confirmás (por defecto no), borra TODO,
   también los ZIP, sin pasar por la Papelera. No toca las bases de SQL. Se niega si la carpeta contiene (o está
   dentro de) Dropbox o el código fuente, o si contiene otra carpeta configurada (por ejemplo, la de bases locales).

   Se guarda en MantisToolbox.toml, al lado del .exe (sigue siendo portable: se copian los dos juntos).
   La contraseña se guarda cifrada con DPAPI de Windows: solo la puede leer el mismo usuario en el mismo
   equipo. Si copiás el .toml a otra PC, volvé a cargar la contraseña desde el menú.

   También se puede editar a mano (rutas entre comillas simples):

     dropbox = 'C:\Users\yo\Dropbox'
     destino = 'D:\Bases Clientes'
     backups_locales = 'D:\Backups Mantis'
     scripts = 'C:\mantis\desarrollo\MantisNet.Databases'
     actualizar_al_restaurar_local = "preguntar"   # o "automatico"

     [sql]
     servidor = 'SERVIDOR\MANTIS2019'
     autenticacion = "sql"          # o "windows"
     usuario = "sa"
     contrasenia = 'mi_clave'       # texto plano: al guardar desde el menú se reemplaza por la versión cifrada

   Prioridad: parámetros de línea de comando > variables de entorno > MantisToolbox.toml > por defecto.

Opciones:
  --config           abre la configuración
  --listar           lista las bases del servidor con su versión (no modifica nada)
  --limpiar          A3: libera espacio en la carpeta de backups (sin terminal y sin --si solo muestra la lista)
  --cliente N        A1 sin preguntar el cliente (varios separados por coma: --cliente 21,47)
  --restaurar-local  A2: marcar backups de la carpeta de bases locales
  --archivo RUTA     A2 con ese archivo (Comun o ContAgro según el nombre)
  --carpeta-local RUTA  carpeta de bases locales para esta ejecución. Variable: MANTIS_BACKUPS_LOCALES
  --contagro N       no pregunta la ContAgro (0 = ninguna)
  --todas                  B1: todas las bases del servidor
  --actualizar-cliente N   B2: todas las bases del cliente N
  --base NOMBRE            B3: una sola base (ej: --base Mantis_ContAgro_0047_0002)
  --si               no pide confirmación
  --servidor X       instancia SQL (por defecto .\MANTIS2019 = instancia local de este equipo; acepta EQUIPO\INST,PUERTO). Variable: MANTIS_SQL_SERVER
  --dropbox RUTA     carpeta de Dropbox. Variable: MANTIS_DROPBOX
  --destino RUTA     carpeta de backups (por defecto C:\Bases Clientes). Variable: MANTIS_BASES_CLIENTES
  --scripts RUTA     carpeta MantisNet.Databases. Variable: MANTIS_SCRIPTS
  --sin-actualizar   A1 / A2: solo restaura, no ejecuta los scripts

Ejemplos:
  MantisToolbox.exe --cliente 47 --contagro 1
  MantisToolbox.exe --archivo "C:\Bases Clientes\0047\Mantis_ContAgro_0047_0002_20261123_000002.zip"
  MantisToolbox.exe --actualizar-cliente 47
  MantisToolbox.exe --base Mantis_Comun_0122
  MantisToolbox.exe --todas --si

Sin terminal (scripts, MCP) no se pregunta nada: si falta un dato (cliente, ContAgro, backup)
o la confirmación (--si), sale con código 2 y dice qué falta y las opciones. No modifica nada.

Para instancias locales lee el puerto del registro (no necesita SQL Server Browser).
Para restaurar, el login SQL necesita rol sysadmin o dbcreator.

Código fuente: carpeta mantis-toolbox (Rust). Compilar con:  cargo build --release

Armado de versiones Win
----------------------------
Menú "Armado de versiones Win" o consola: MantisToolbox win --completo --version 59.2053.1 --si [--dropbox] [--svn] [--dry-run]
Versión propuesta sin modificar nada: MantisToolbox win --sugerir
Ver README.md (sección "Armado de versiones Win") para etapas, opciones y limitaciones.

Armado de versiones Web
-----------------------
Menú "Armado de versiones Web" o consola: MantisToolbox web --completo --version 59.2052.2 --si [--dropbox] [--svn] [--dry-run]
Versión propuesta sin modificar nada: MantisToolbox web --sugerir
Ver README.md (sección "Armado de versiones Web").
