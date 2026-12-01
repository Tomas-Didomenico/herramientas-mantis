# Herramientas Mantis

Herramientas de consola para el trabajo diario con las bases de Mantis.

## ActualizadorBases

Herramienta en Rust (`actualizador-bases/`) para:

- **Restaurar bases**
  - Un cliente desde Dropbox: busca el último backup de `Mantis_Comun_NNNN` y de cada `Mantis_ContAgro_NNNN_EEEE`, lo copia a `C:\Bases Clientes\NNNN`, lo descomprime y lo restaura.
  - Una base desde una carpeta local: por el nombre del archivo detecta si es Comun o ContAgro, el cliente y el número de ContAgro.
  - Reconoce backups `.zip`, `.bck`, `.bak` y sin extensión, con fecha opcional al principio o al final (por ejemplo, `20261127_041121_Mantis_Contagro_0170_0004`).
- **Actualizar bases** con el último script acumulado de `MantisNet.Databases`: todas las bases del servidor, todas las de un cliente o una sola. Saltea las que ya están al día y recrea las vistas de la Comun en las ContAgro.
- **Configuración** (`ActualizadorBases.toml` junto al exe): rutas, servidor SQL y autenticación Windows o SQL (contraseña cifrada con DPAPI).

El detalle de uso, menús y parámetros está en [README.txt](README.txt).

## Compilar

Requiere Rust (toolchain MSVC) en Windows x64.

```powershell
cd actualizador-bases
cargo build --release
cargo test --release
```

El ejecutable queda en `actualizador-bases\target\release\ActualizadorBases.exe`. Es portable: enlaza el runtime de C de forma estática, así que no necesita el Visual C++ Redistributable.
