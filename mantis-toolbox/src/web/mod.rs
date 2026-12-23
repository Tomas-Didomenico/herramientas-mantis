//! Armado de versiones de Mantis Web (Mantis Toolbox).
//!
//! `dotnet publish -c Release` de `MantisWeb.csproj` hace casi todo (compila Vue, FormatMigrator y arma el
//! Chromium de Playwright); acá se agrega el versionado, la validación, el ZIP, Dropbox y el commit SVN.
//! Menú: «Armado de versiones Web». Consola: `MantisToolbox web --completo ...`.

pub mod flujo;
pub mod proyecto;
pub mod validacion;

use anyhow::{bail, Context, Result};
use console::style;
use dialoguer::{theme::ColorfulTheme, Input, MultiSelect, Select};

use crate::versiones::{Opciones, SALIDA_OK, SALIDA_USO};
use crate::winforms::version::Version;
use crate::consola::{aviso, info, titulo};
use flujo::{Contexto, Etapa};

// ── Menú interactivo ────────────────────────────────────────────────────────

pub fn menu() -> Result<()> {
    let tema = ColorfulTheme::default();
    loop {
        println!();
        let eleccion = Select::with_theme(&tema)
            .with_prompt("Armado de versiones Web")
            .items(&["Generar versión completa (con Dropbox y SVN opcionales)", "Generar versión personalizada", "Volver al menú principal"])
            .default(0)
            .interact()?;
        let seleccion = match eleccion {
            0 => flujo::etapas_completo(),
            1 => {
                let marcadas = MultiSelect::with_theme(&tema)
                    .with_prompt("Qué hacer (espacio = marcar, Enter = confirmar)")
                    .items(&["Armar el ZIP de la versión", "Subir a Dropbox (opcional)", "Commit SVN del csproj (opcional)"])
                    .defaults(&[true, false, false])
                    .interact()?;
                if marcadas.is_empty() {
                    aviso("No se seleccionó ningún paso.");
                    continue;
                }
                let mut v = Vec::new();
                for i in marcadas {
                    match i {
                        0 => v.extend(flujo::etapas_zip()),
                        1 => v.push(Etapa::Dropbox),
                        _ => v.push(Etapa::Svn),
                    }
                }
                v
            }
            _ => return Ok(()),
        };
        if let Err(e) = correr_interactivo(seleccion) {
            println!("{} {e:#}", style("✖ ERROR:").red().bold());
        }
    }
}

fn correr_interactivo(seleccion: Vec<Etapa>) -> Result<()> {
    let tema = ColorfulTheme::default();
    let cfg = crate::config::Config::cargar_web()?;
    let s = flujo::sugerir(&cfg)?;
    mostrar_deteccion(&s);
    // Si hay un incremental sin acumulativo, se pregunta cuál armar (por defecto, la sub-versión)
    let mut propuesta = s.propuesta;
    if let Some(alt) = s.alternativa {
        let items = [format!("{} (sub-versión, con los acumulativos que ya existen)", s.propuesta), format!("{alt} (incluye el incremental que todavía no tiene acumulativo)")];
        if Select::with_theme(&tema).with_prompt("Hay un incremental sin acumulativo: ¿qué versión armar?").items(&items).default(0).interact()? == 1 {
            propuesta = alt;
        }
    }
    let version = loop {
        let texto: String = Input::with_theme(&tema).with_prompt("Versión a generar (Comun.ContAgro.Revisión, ej. 59.2052.2)").default(propuesta.to_string()).interact_text()?;
        match Version::parsear(&texto) {
            Ok(v) if v.major == crate::winforms::version::MAJOR => break v,
            Ok(_) => aviso("Versión inválida: usá Comun.ContAgro.Revisión (ej. 59.2052.2)."),
            Err(e) => aviso(format!("{e}")),
        }
    };
    let mut ctx = Contexto::nuevo(cfg, version, Opciones { interactivo: true, ..Default::default() });
    ctx.ejecutar(seleccion);
    Ok(())
}

fn mostrar_deteccion(s: &flujo::Sugerencia) {
    titulo("Detección de versiones");
    let n = |o: Option<u32>| o.map_or("(ninguno)".to_owned(), |v| v.to_string());
    info(format!("Último ZIP en Dropbox: {}", s.zips.last().map_or("(ninguno)".to_owned(), |z| z.1.display().to_string())));
    info(format!("Comun:    último incremental {}  ·  último acumulado {}", n(s.ultimo_comun), n(s.acumulado_comun)));
    info(format!("ContAgro: último incremental {}  ·  último acumulado {}", n(s.ultimo_contagro), n(s.acumulado_contagro)));
    for a in &s.avisos {
        aviso(a);
    }
}

// ── Consola ─────────────────────────────────────────────────────────────────

const AYUDA: &str = "\
Armado de versiones de Mantis Web.

Uso: MantisToolbox web <modo> [opciones]

Modos (uno):
  --sugerir                  solo muestra la versión propuesta y lo detectado (no modifica nada)
  --completo                 todas las etapas
  --zip                      todo hasta el ZIP (sin Dropbox ni SVN)
  --pasos a,b,c              solo esas etapas: preparar, restaurar, versionado, publicar, validar, zip,
                             dropbox, svn

Opciones:
  --version 59.2052.2        versión a generar (por defecto, la propuesta automática)
  --dry-run                  muestra qué haría, sin modificar archivos ni publicar
  --si                       responde sí a las confirmaciones (sin esto, la consola no modifica nada)
  --reemplazar               permite reemplazar la carpeta publicada, el ZIP final o el ZIP de Dropbox
  --dropbox                  además, copia el ZIP a Dropbox y pasa la versión anterior al respaldo (las más
                             viejas se eliminan); requiere --si
  --svn                      además, hace commit SVN del csproj (requiere svn.exe); requiere --si
  --mensaje-svn TEXTO        mensaje del commit (por defecto «Versión Web Minor.Build.Revision»)
  --destino RUTA  --proyecto RUTA

Códigos de salida: 0 correcto · 1 falló una etapa · 2 uso/confirmación · 3 validación bloqueante.
Si hay un incremental sin acumulativo, la consola propone la sub-versión; para la otra, usá --version.";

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
    destino: Option<String>,
    proyecto: Option<String>,
    ayuda: bool,
}

fn parsear_args(args: &[String]) -> Result<ArgsCli> {
    let mut a = ArgsCli::default();
    let mut it = args.iter();
    let modo = |a: &mut ArgsCli, sel: Vec<Etapa>| -> Result<()> {
        if a.seleccion.is_some() {
            bail!("Usá un solo modo: --completo, --zip o --pasos");
        }
        a.seleccion = Some(sel);
        Ok(())
    };
    while let Some(x) = it.next() {
        let mut valor = || it.next().cloned().with_context(|| format!("Falta el valor de {x}"));
        match x.as_str() {
            "--sugerir" => a.sugerir = true,
            "--completo" => modo(&mut a, flujo::etapas_completo())?,
            "--zip" => modo(&mut a, flujo::etapas_zip())?,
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
            "--destino" => a.destino = Some(valor()?),
            "--proyecto" => a.proyecto = Some(valor()?),
            "--help" | "-h" | "/?" => a.ayuda = true,
            otro => bail!("Opción desconocida: {otro} (usá web --help)"),
        }
    }
    Ok(a)
}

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
        return Ok(if a.ayuda { 0 } else { SALIDA_USO });
    }
    let mut cfg = crate::config::Config::cargar_web()?;
    if let Some(v) = &a.destino { cfg.destino = v.clone() }
    if let Some(v) = &a.proyecto { cfg.proyecto = v.clone() }
    let s = flujo::sugerir(&cfg)?;
    if a.sugerir {
        mostrar_deteccion(&s);
        crate::consola::ok(format!("Versión propuesta: {}", s.propuesta));
        if let Some(alt) = s.alternativa {
            info(format!("Alternativa (incluye el incremental sin acumulativo): {alt}  →  --version {alt}"));
        }
        return Ok(SALIDA_OK);
    }
    for av in &s.avisos {
        aviso(av);
    }
    let version = match &a.version {
        Some(t) => Version::parsear(t)?,
        None => s.propuesta,
    };
    if version.major != crate::winforms::version::MAJOR {
        bail!("Versión inválida: usá Comun.ContAgro.Revisión (ej. 59.2052.2)");
    }
    let opciones = Opciones { dry_run: a.dry_run, interactivo: false, si: a.si, reemplazar: a.reemplazar, publicar_ok: a.dropbox, svn_ok: a.svn };
    let mut ctx = Contexto::nuevo(cfg, version, opciones);
    ctx.mensaje_svn = a.mensaje_svn;
    Ok(ctx.ejecutar(a.seleccion.unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parsea_modos_y_opciones() {
        let a = parsear_args(&v(&["--zip", "--version", "59.2052.2", "--dry-run"])).unwrap();
        assert_eq!(a.seleccion, Some(flujo::etapas_zip()));
        assert!(a.dry_run && a.version.as_deref() == Some("59.2052.2"));
        assert!(parsear_args(&v(&["--completo", "--zip"])).is_err());
        assert!(parsear_args(&v(&["--pasos", "nada"])).is_err());
        assert_eq!(parsear_args(&v(&["--pasos", "zip,dropbox"])).unwrap().seleccion, Some(vec![Etapa::Zip, Etapa::Dropbox]));
        assert!(parsear_args(&v(&["--sugerir"])).unwrap().sugerir);
        assert_eq!(cli(&v(&["--sugerir", "--zip"])), SALIDA_USO);
    }
}
