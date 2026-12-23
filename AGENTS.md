# Guía para IAs que modifican este repo

Qué hace el programa y cómo se usa: [README.md](README.md), [README.txt](README.txt) y `MantisToolbox --help`. Acá va solo lo que no está ahí.

## No ejecutar sin permiso expreso del usuario

La herramienta trabaja sobre bases reales de clientes, Dropbox y SVN.

- `--si` confirma sin preguntar: restaurar **reemplaza** bases y actualizar les corre scripts.
- `--limpiar --si` borra archivos de la carpeta de backups.
- `win` / `web` con `--dropbox`, `--svn` o `--reemplazar` publican, commitean o pisan archivos. `--dropbox --si` además elimina de Dropbox las versiones viejas (solo se respalda la última).

Para mirar sin modificar: `--listar`, `win --sugerir`, `web --sugerir`, `--completo --dry-run` y `--limpiar` sin `--si` y sin terminal (`< NUL`).

## Mapa del código (`mantis-toolbox/src`)

- `main.rs`: entrada y menú principal. `opciones.rs`: parámetros y texto de `--help`. `consola.rs`: mensajes y preguntas.
- `bases/`: restaurar (Dropbox y carpeta local), actualizar bases y liberar espacio. Se apoya en `sql.rs`, `actualizar.rs`, `archivos.rs` y `buscar.rs`.
- `winforms/` y `web/`: armado de versiones. Lo que sirve para las dos va en `versiones.rs`, no duplicado.

## Verificar

```powershell
cd mantis-toolbox
cargo test --locked
cargo test --locked -- --ignored   # restauración real: crea y borra su propia base en el SQL local
```

Correr los tests a mano: no dar por hecho que los corrió GitHub Actions, revisar que el workflow haya terminado bien.

## Reglas

- Código, mensajes y documentación en español. Archivos con fin de línea CRLF.
- Toda pregunta al usuario pasa antes por `sin_preguntar` o `confirmar`: sin terminal no se puede quedar esperando, sale con código 2.
- Lo que borra, pisa o publica se confirma antes y tiene test.
- Si cambia una opción o un menú, actualizar `--help`, `README.md` y `README.txt`.
- No subir `MantisToolbox.toml` (configuración y contraseña de cada usuario), ejecutables ni backups.
