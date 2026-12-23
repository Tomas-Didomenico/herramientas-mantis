//! Armado de versiones de Mantis Win (Mantis Toolbox).
//!
//! Procedimiento que automatiza (comprobado contra `Version 59.2052.1.zip` y `MantisNet.Databases`):
//!   1. Se parte del ZIP de la versión anterior (conserva DLL externas, plantillas y ejecutables que no se compilan).
//!   2. Se sube la versión en `Mantis/Properties/AssemblyInfo.cs`.
//!   3. Se generan los acumulativos SQL de Comun y ContAgro (`ActualizacionComun.sql` / `Actualizacion.sql`).
//!   4. Rebuild Release de `Mantis.sln` con Visual Studio 2008.
//!   5. Se reemplazan solo los 12 binarios propios y los SQL (como `.dll`, que en realidad son scripts).
//!   6. Se valida y se genera `Version Minor.Build.Revision.zip` plano.
//!
//! Uso desde consola: `MantisToolbox winforms --help`.

pub mod acumulativo;
pub mod compilacion;
pub mod empaquetado;
pub mod flujo;
pub mod svn;
pub mod validacion;
pub mod version;

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use console::style;
use dialoguer::{theme::ColorfulTheme, Input, MultiSelect, Select};

use crate::consola::{aviso, info, ok, titulo};
use crate::versiones::{Opciones, SALIDA_FALLA, SALIDA_OK, SALIDA_USO};
use flujo::{Contexto, Etapa};
use version::Version;

// ── Menú interactivo ────────────────────────────────────────────────────────

pub fn menu() -> Result<()> {
    let tema = ColorfulTheme::default();
    loop {
        println!();
        let eleccion = Select::with_theme(&tema)
            .with_prompt("Armado de versiones Win")
            .items(&[
                "Generar versión completa",
                "Generar versión personalizada (seleccionar pasos)",
                "Generar SQL acumulativos",
                "Compilar solución",
                "Empaquetar versión (y subir a Dropbox)",
                "Volver al menú principal",
            ])
            .default(0)
            .interact()?;
        let seleccion = match eleccion {
            0 => flujo::etapas_completo(),
            1 => {
                let marcadas = MultiSelect::with_theme(&tema)
                    .with_prompt("Qué hacer (espacio = marcar, Enter = confirmar)")
                    .items(&["Armar el ZIP de la versión", "Subir a Dropbox (opcional)", "Commit SVN de AssemblyInfo y acumulativos (opcional)"])
                    .defaults(&[true, false, false])
                    .interact()?;
                if marcadas.is_empty() {
                    aviso("No se seleccionó ningún paso.");
                    continue;
                }
                let mut v = Vec::new();
                for i in marcadas {
                    match i {
                        0 => v.extend(Etapa::TODAS.iter().copied().filter(|e| *e <= Etapa::Zip)),
                        1 => v.push(Etapa::Publicar),
                        _ => v.push(Etapa::Svn),
                    }
                }
                v
            }
            2 => flujo::etapas_sql(),
            3 => flujo::etapas_compilar(),
            4 => flujo::etapas_empaquetar(),
            _ => return Ok(()),
        };
        if let Err(e) = correr_interactivo(seleccion) {
            println!("{} {e:#}", style("✖ ERROR:").red().bold());
        }
    }
}

fn correr_interactivo(seleccion: Vec<Etapa>) -> Result<()> {
    let tema = ColorfulTheme::default();
    let cfg = crate::config::Config::cargar_winforms()?;
    let s = flujo::sugerir(&cfg)?;
    mostrar_deteccion(&s);

    let version = loop {
        let texto: String = Input::with_theme(&tema).with_prompt("Versión a generar (Comun.ContAgro.Revisión, ej. 59.2052.2)").default(s.propuesta.to_string()).interact_text()?;
        match Version::parsear(&texto) {
            Ok(v) if v.major == version::MAJOR => break v,
            Ok(_) => aviso("Versión inválida: usá Comun.ContAgro.Revisión (ej. 59.2052.2)."),
            Err(e) => aviso(format!("{e}")),
        }
    };
    // ZIP base: las versiones anteriores a la elegida, de la más nueva a la más vieja
    let candidatos: Vec<&(Version, PathBuf)> = s.zips.iter().rev().filter(|z| z.0 < version).collect();
    let base = match candidatos.len() {
        0 => None,
        1 => Some(candidatos[0].1.clone()),
        _ => {
            let items: Vec<String> = candidatos.iter().map(|z| format!("{}  ({})", z.0.nombre_zip(), z.1.display())).collect();
            let i = Select::with_theme(&tema).with_prompt("ZIP base (versión anterior)").items(&items).default(0).interact()?;
            Some(candidatos[i].1.clone())
        }
    };
    let mut ctx = Contexto::nuevo(cfg, version, base, Opciones { interactivo: true, ..Default::default() });
    ctx.ejecutar(seleccion);
    Ok(())
}

fn mostrar_deteccion(s: &flujo::Sugerencia) {
    titulo("Detección de versiones");
    let n = |o: Option<u32>| o.map_or("(ninguno)".to_owned(), |v| v.to_string());
    info(format!("Último ZIP: {}", s.zip_base.as_ref().map_or("(ninguno)".to_owned(), |z| z.1.display().to_string())));
    info(format!("Comun:    último incremental {}  ·  último acumulado {}", n(s.ultimo_comun), n(s.acumulado_comun)));
    info(format!("ContAgro: último incremental {}  ·  último acumulado {}", n(s.ultimo_contagro), n(s.acumulado_contagro)));
    info(format!("AssemblyInfo.cs: {}", s.assembly.map_or("(no se pudo leer)".to_owned(), |v| v.to_string())));
    for a in &s.avisos {
        aviso(a);
    }
}

// ── Consola ─────────────────────────────────────────────────────────────────

const AYUDA: &str = "\
Armado de versiones de Mantis Win.

Uso: MantisToolbox winforms <modo> [opciones]

Modos (uno):
  --sugerir                  solo muestra la versión propuesta y lo detectado (no modifica nada)
  --completo                 todas las etapas
  --pasos a,b,c              solo esas etapas: preparar, versionado, sql-comun, sql-contagro, compilar,
                             binarios, scripts, validar, zip, dropbox, svn (alias: empaquetar = zip)
  --sql                      acumulativos de Comun y ContAgro
  --compilar                 solo compilar
  --empaquetar               preparar, binarios, scripts, validar y zip (sin compilar)

Opciones:
  --version 59.2053.1        versión a generar (por defecto, la propuesta automática)
  --dry-run                  muestra qué haría, sin modificar archivos ni compilar
  --si                       responde sí a las confirmaciones (sin esto, la consola no modifica nada)
  --reemplazar               permite reemplazar la carpeta de trabajo, acumulados inválidos o el ZIP final
  --dropbox                  además, copia el ZIP a la carpeta de versiones anteriores (Dropbox) y pasa la
                             versión anterior al respaldo (las más viejas se eliminan); requiere --si
  --svn                      además, hace commit SVN de AssemblyInfo.cs y los acumulativos; requiere --si
  --mensaje-svn TEXTO        mensaje del commit (por defecto «Versión Minor.Build.Revision»)
  --zip-base RUTA            ZIP de la versión anterior (por defecto, el último)
  --destino RUTA             carpeta de destino (por defecto, la configurada)
  --databases RUTA  --build RUTA  --solucion RUTA

Códigos de salida: 0 correcto · 1 falló una etapa · 2 uso/dependencias/confirmación · 3 validación bloqueante.
Solo sube a Dropbox o commitea en SVN con --dropbox / --svn y --si (aunque se use --completo).
Nunca ejecuta SQL contra una base.";

#[derive(Debug, Default, PartialEq)]
struct ArgsCli {
    seleccion: Option<Vec<Etapa>>,
    sugerir: bool,
    version: Option<String>,
    dry_run: bool,
    si: bool,
    reemplazar: bool,
    dropbox: bool,
    svn: bool,
    mensaje_svn: Option<String>,
    zip_base: Option<PathBuf>,
    destino: Option<String>,
    databases: Option<String>,
    build: Option<String>,
    solucion: Option<String>,
    ayuda: bool,
}

fn parsear_args(args: &[String]) -> Result<ArgsCli> {
    let mut a = ArgsCli::default();
    let mut it = args.iter();
    let modo = |a: &mut ArgsCli, sel: Vec<Etapa>| -> Result<()> {
        if a.seleccion.is_some() {
            bail!("Usá un solo modo: --completo, --pasos, --sql, --compilar o --empaquetar");
        }
        a.seleccion = Some(sel);
        Ok(())
    };
    while let Some(x) = it.next() {
        let mut valor = || it.next().cloned().with_context(|| format!("Falta el valor de {x}"));
        match x.as_str() {
            "--sugerir" => a.sugerir = true,
            "--completo" => modo(&mut a, flujo::etapas_completo())?,
            "--sql" => modo(&mut a, flujo::etapas_sql())?,
            "--compilar" => modo(&mut a, flujo::etapas_compilar())?,
            "--empaquetar" => modo(&mut a, flujo::etapas_empaquetar())?,
            "--pasos" => {
                let v = valor()?;
                let mut sel = Vec::new();
                for p in v.split(',').filter(|p| !p.trim().is_empty()) {
                    sel.push(Etapa::desde_clave(p).with_context(|| format!("Paso desconocido: '{p}' (usá --help)"))?);
                }
                if sel.is_empty() {
                    bail!("--pasos no puede estar vacío");
                }
                modo(&mut a, sel)?
            }
            "--version" => a.version = Some(valor()?),
            "--dry-run" => a.dry_run = true,
            "--si" | "-y" => a.si = true,
            "--reemplazar" => a.reemplazar = true,
            "--dropbox" => a.dropbox = true,
            "--svn" => a.svn = true,
            "--mensaje-svn" => a.mensaje_svn = Some(valor()?),
            "--zip-base" => a.zip_base = Some(PathBuf::from(valor()?)),
            "--destino" => a.destino = Some(valor()?),
            "--databases" => a.databases = Some(valor()?),
            "--build" => a.build = Some(valor()?),
            "--solucion" => a.solucion = Some(valor()?),
            "--help" | "-h" | "/?" => a.ayuda = true,
            otro => bail!("Opción desconocida: {otro} (usá winforms --help)"),
        }
    }
    Ok(a)
}

/// Ejecución no interactiva. Nunca espera una tecla. Devuelve el código de salida.
pub fn cli(args: &[String]) -> i32 {
    match cli_interno(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e:#}");
            SALIDA_USO
        }
    }
}

fn cli_interno(args: &[String]) -> Result<i32> {
    let a = parsear_args(args)?;
    if a.sugerir && a.seleccion.is_some() {
        bail!("--sugerir no se combina con un modo");
    }
    if a.ayuda || (a.seleccion.is_none() && !a.sugerir) {
        println!("{AYUDA}");
        return Ok(if a.ayuda { SALIDA_OK } else { SALIDA_USO });
    }
    let mut cfg = crate::config::Config::cargar_winforms()?;
    if let Some(v) = &a.destino { cfg.destino = v.clone() }
    if let Some(v) = &a.databases { cfg.databases = v.clone() }
    if let Some(v) = &a.build { cfg.build = v.clone() }
    if let Some(v) = &a.solucion { cfg.solucion = v.clone() }

    let s = flujo::sugerir(&cfg)?;
    if a.sugerir {
        mostrar_deteccion(&s);
        ok(format!("Versión propuesta: {}", s.propuesta));
        return Ok(SALIDA_OK);
    }
    let version = match &a.version {
        Some(v) => Version::parsear(v)?,
        None => s.propuesta,
    };
    if version.major != version::MAJOR {
        bail!("Versión inválida: usá Comun.ContAgro.Revisión (ej. 59.2052.2)");
    }
    let base = a.zip_base.clone().or_else(|| s.zips.iter().rev().find(|z| z.0 < version).map(|z| z.1.clone()));
    if a.version.is_none() {
        info(format!("Versión propuesta automáticamente: {version}"));
    }
    for av in &s.avisos {
        aviso(av);
    }
    let mut seleccion = a.seleccion.clone().unwrap();
    // Publicar y commitear son acciones hacia afuera: en consola solo se hacen si se piden expresamente
    // (--completo y --empaquetar incluyen esas etapas, pero sin --dropbox / --svn quedan omitidas)
    let publicar = a.dropbox;
    let svn = a.svn;
    if a.dropbox && !seleccion.contains(&Etapa::Publicar) { seleccion.push(Etapa::Publicar) }
    if a.svn && !seleccion.contains(&Etapa::Svn) { seleccion.push(Etapa::Svn) }
    let mut ctx = Contexto::nuevo(cfg, version, base, Opciones { dry_run: a.dry_run, interactivo: false, si: a.si, reemplazar: a.reemplazar, publicar_ok: publicar, svn_ok: svn });
    ctx.mensaje_svn = a.mensaje_svn;
    let codigo = ctx.ejecutar(seleccion);
    Ok(if codigo == SALIDA_OK { SALIDA_OK } else if codigo == SALIDA_USO { SALIDA_USO } else { codigo.max(SALIDA_FALLA) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn argumentos_de_consola() {
        let a = parsear_args(&v(&["--completo", "--version", "2.59.2053.1", "--dry-run"])).unwrap();
        assert_eq!(a.seleccion.unwrap().len(), 11);
        assert!(a.dry_run && !a.si);
        assert_eq!(a.version.as_deref(), Some("2.59.2053.1"));

        let a = parsear_args(&v(&["--pasos", "versionado,sql-contagro,compilar,empaquetar"])).unwrap();
        assert_eq!(a.seleccion.unwrap(), vec![Etapa::Version, Etapa::AcumContAgro, Etapa::Compilar, Etapa::Zip]);

        assert!(parsear_args(&v(&["--completo", "--sql"])).is_err());
        assert!(parsear_args(&v(&["--pasos", "inexistente"])).is_err());
        assert!(parsear_args(&v(&["--raro"])).is_err());
        assert!(parsear_args(&v(&["--version"])).is_err());
        assert!(parsear_args(&v(&["--sugerir"])).unwrap().sugerir);
        assert_eq!(cli(&v(&["--sugerir", "--sql"])), SALIDA_USO);
    }

    #[test]
    fn sin_modo_devuelve_codigo_de_uso() {
        assert_eq!(cli(&v(&[])), SALIDA_USO);
        assert_eq!(cli(&v(&["--help"])), SALIDA_OK);
    }
}
