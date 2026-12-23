//! Lo que comparten los armados de versiones Win y Web: opciones, corrida de etapas, resumen,
//! respaldo del archivo de versión, cierre del ZIP, publicación en Dropbox y commit SVN.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use chrono::Local;
use console::style;
use dialoguer::{theme::ColorfulTheme, Confirm, Input};

use crate::archivos::{copiar_con_progreso, formatear_tamanio};
use crate::consola::{aviso, humano, info, ok, titulo};
use crate::winforms::empaquetado;
use crate::winforms::svn;
use crate::winforms::version::Version;

pub const SALIDA_OK: i32 = 0;
pub const SALIDA_FALLA: i32 = 1;
pub const SALIDA_USO: i32 = 2; // argumentos inválidos, dependencias faltantes o falta de confirmación
pub const SALIDA_VALIDACION: i32 = 3;

/// Error de validación bloqueante (código de salida 3).
#[derive(Debug)]
pub struct ValidacionFallida(pub String);
impl std::fmt::Display for ValidacionFallida {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for ValidacionFallida {}

#[derive(Debug)]
pub enum Estado {
    Hecha,
    Omitida(String),
    Simulada,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Opciones {
    pub dry_run: bool,
    pub interactivo: bool,
    /// Responde "sí" a las confirmaciones normales (no autoriza a pisar archivos existentes).
    pub si: bool,
    /// Autoriza a reemplazar carpeta de trabajo, acumulados inválidos o ZIP final existentes.
    pub reemplazar: bool,
    /// Consola: se pidió expresamente subir a Dropbox / hacer commit SVN (en el menú se pregunta).
    pub publicar_ok: bool,
    pub svn_ok: bool,
}

impl Opciones {
    /// Confirmación: en dry-run no se pregunta; en consola solo con `--si`.
    pub fn confirmar(&self, pregunta: &str, defecto: bool) -> Result<bool> {
        if self.dry_run || (self.si && !self.interactivo) {
            return Ok(true);
        }
        if self.interactivo {
            return Ok(Confirm::with_theme(&ColorfulTheme::default()).with_prompt(pregunta).default(defecto).interact()?);
        }
        bail!("{pregunta} — requiere confirmación (usá --si)")
    }

    /// Pregunta si hacer una acción hacia afuera (Dropbox / SVN). En el menú siempre se pregunta (por
    /// defecto "no"); en consola solo se hace si se pidió expresamente y hay `--si`.
    pub fn autorizada(&self, pregunta: &str, pedida_en_consola: bool) -> Result<bool> {
        if self.interactivo {
            return Ok(Confirm::with_theme(&ColorfulTheme::default()).with_prompt(pregunta).default(false).interact()?);
        }
        Ok(pedida_en_consola && self.si)
    }

    /// Si `destino` existe pide autorización para pisarlo (en el menú se pregunta; en consola hace falta
    /// --reemplazar). Devuelve si hay que reemplazar; falla si no se autorizó.
    pub fn reemplazo_autorizado(&self, destino: &Path) -> Result<bool> {
        if !destino.exists() {
            return Ok(false);
        }
        if !(self.interactivo || self.reemplazar) || !self.confirmar(&format!("{} ya existe. ¿Reemplazarlo?", destino.display()), false)? {
            bail!("{} ya existe: no se sobrescribe sin autorización (--reemplazar)", destino.display());
        }
        Ok(true)
    }

    pub fn mensaje_commit(&self, pedido: &Option<String>, por_defecto: String) -> Result<String> {
        Ok(match (pedido, self.interactivo) {
            (Some(m), _) => m.clone(),
            (None, true) => Input::<String>::with_theme(&ColorfulTheme::default()).with_prompt("Mensaje del commit").default(por_defecto).interact_text()?,
            (None, false) => por_defecto,
        })
    }
}

// ── Corrida de etapas ───────────────────────────────────────────────────────

/// (etapa, resultado para mostrar, duración)
pub type Resultados<E> = Vec<(E, String, Duration)>;

const FALLO: &str = "FALLÓ";

/// Corre las etapas en orden y se detiene en la primera que falla. Devuelve los resultados y el código de salida.
pub fn correr_etapas<E: Copy>(orden: Vec<E>, nombre: fn(E) -> &'static str, mut ejecutar: impl FnMut(E) -> Result<Estado>) -> (Resultados<E>, i32) {
    let mut resultados = Vec::new();
    for e in orden {
        titulo(nombre(e));
        let t = Instant::now();
        match ejecutar(e) {
            Ok(estado) => {
                let txt = match estado {
                    Estado::Hecha => "hecha".to_owned(),
                    Estado::Simulada => "simulada".to_owned(),
                    Estado::Omitida(m) => format!("omitida ({m})"),
                };
                resultados.push((e, txt, t.elapsed()));
            }
            Err(err) => {
                println!("  {} {}", style("✖").red().bold(), style(format!("{err:#}")).red());
                resultados.push((e, FALLO.into(), t.elapsed()));
                return (resultados, if err.is::<ValidacionFallida>() { SALIDA_VALIDACION } else { SALIDA_FALLA });
            }
        }
    }
    (resultados, SALIDA_OK)
}

/// La corrida falló en `limite` o antes.
pub fn fallo_hasta<E: PartialOrd>(resultados: &Resultados<E>, limite: E) -> bool {
    resultados.last().is_some_and(|(e, r, _)| r == FALLO && *e <= limite)
}

pub fn mostrar_resumen<E: Copy>(resultados: &Resultados<E>, nombre: fn(E) -> &'static str, generados: &[String], total: Duration) {
    titulo("Resumen");
    for (e, r, d) in resultados {
        let marca = if r == FALLO { style("✖").red().bold() } else { style("✔").green().bold() };
        println!("  {marca} {:<52} {r} ({}s)", nombre(*e), d.as_secs());
    }
    for g in generados {
        info(g);
    }
    info(format!("Tiempo total: {}", humano(total.as_secs())));
}

// ── Archivo de versión (AssemblyInfo.cs / csproj) ───────────────────────────

/// Escribe `nuevo` en `ruta`, dejando antes una copia de `original` en la carpeta temporal (por si se
/// cierra el programa). El que llama guarda `original` en memoria para `restaurar_original`.
pub fn escribir_con_respaldo(ruta: &Path, original: &[u8], nuevo: &[u8]) -> Result<()> {
    let respaldo = std::env::temp_dir().join("MantisToolbox");
    fs::create_dir_all(&respaldo)?;
    let copia = respaldo.join(format!("{}.{}.bak", nombre_archivo(ruta), Local::now().format("%Y%m%d_%H%M%S")));
    fs::write(&copia, original).with_context(|| format!("No se pudo guardar el respaldo {}", copia.display()))?;
    info(format!("Respaldo: {}", copia.display()));
    fs::write(ruta, nuevo).with_context(|| format!("No se pudo escribir {}", ruta.display()))?;
    ok(format!("{} actualizado", nombre_archivo(ruta)));
    Ok(())
}

pub fn restaurar_original(ruta: &Path, original: Vec<u8>) {
    match fs::write(ruta, original) {
        Ok(()) => info(format!("{} restaurado a su contenido original.", nombre_archivo(ruta))),
        Err(e) => aviso(format!("No se pudo restaurar {}: {e}", nombre_archivo(ruta))),
    }
}

fn nombre_archivo(ruta: &Path) -> String {
    ruta.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

// ── ZIP y Dropbox ───────────────────────────────────────────────────────────

/// Prueba el ZIP temporal, lo mueve a su lugar definitivo e informa tamaño y SHA-256.
pub fn cerrar_zip(tmp: &Path, zip_final: &Path, reemplazar: bool, archivos: usize, inicio: Instant, generados: &mut Vec<String>) -> Result<()> {
    empaquetado::probar_zip(tmp).inspect_err(|_| {
        let _ = fs::remove_file(tmp);
    })?;
    let hash = empaquetado::sha256_archivo(tmp)?;
    let tam = formatear_tamanio(fs::metadata(tmp)?.len());
    empaquetado::mover_zip(tmp, zip_final, reemplazar)?;
    ok(format!("{} ({archivos} archivos, {tam}, {})", zip_final.display(), humano(inicio.elapsed().as_secs())));
    info(format!("SHA-256: {hash}"));
    generados.push(format!("ZIP: {}  {tam}  SHA-256 {hash}", zip_final.display()));
    Ok(())
}

pub struct Publicacion<'a> {
    pub version: Version,
    pub zip: &'a Path,
    /// Carpeta de Dropbox donde se publica.
    pub carpeta: &'a Path,
    /// Carpeta local donde queda la versión anterior (una sola).
    pub anteriores: &'a str,
    pub conservar_anterior: bool,
    pub listar_zips: fn(&Path) -> Result<Vec<(Version, PathBuf)>>,
    pub version_de_nombre: fn(&str) -> Option<Version>,
    /// Si el ZIP ya estaba publicado idéntico, igual se archivan las versiones anteriores (Web).
    pub archivar_si_identico: bool,
}

/// Copia el ZIP a Dropbox (si se autoriza), lo verifica y archiva las versiones anteriores.
pub fn publicar_zip(o: &Opciones, p: &Publicacion, generados: &mut Vec<String>) -> Result<Estado> {
    let nombre = nombre_archivo(p.zip);
    let destino = p.carpeta.join(&nombre);
    if !p.zip.is_file() {
        bail!("No existe el ZIP {}: generalo antes de subirlo", p.zip.display());
    }
    if !o.autorizada(&format!("¿Subir {nombre} a Dropbox ({})?", p.carpeta.display()), o.publicar_ok)? {
        return Ok(Estado::Omitida(if o.interactivo { "el usuario no lo subió".into() } else { "en consola requiere --dropbox y --si".into() }));
    }
    if !p.carpeta.is_dir() {
        bail!("No existe la carpeta de Dropbox {}", p.carpeta.display());
    }
    let hash = empaquetado::sha256_archivo(p.zip)?;
    if destino.exists() {
        if empaquetado::sha256_archivo(&destino)? == hash {
            ok("Ese ZIP ya está en Dropbox, idéntico");
            if !p.archivar_si_identico {
                return Ok(Estado::Omitida("ya publicado, idéntico".into()));
            }
        } else if !o.reemplazar || !o.confirmar(&format!("{} ya existe con otro contenido. ¿Reemplazarlo?", destino.display()), false)? {
            bail!("{} ya existe con otro contenido: no se sobrescribe sin autorización (--reemplazar)", destino.display());
        } else {
            fs::remove_file(&destino)?;
        }
    }
    if !destino.exists() {
        let (copiado, _) = copiar_con_progreso(p.zip, p.carpeta)?;
        if empaquetado::sha256_archivo(&copiado)? != hash {
            bail!("La copia en {} no coincide con el ZIP generado (SHA-256 distinto)", copiado.display());
        }
        ok(format!("Subido a {} (SHA-256 verificado); Dropbox lo sincroniza solo", copiado.display()));
    }
    generados.push(format!("Dropbox: {}", destino.display()));
    // Dropbox queda solo con la versión nueva: la anterior pasa a la carpeta local de respaldo (una sola)
    let viejos: Vec<PathBuf> = (p.listar_zips)(p.carpeta)?.into_iter().filter(|z| z.0 < p.version).map(|z| z.1).collect();
    if !viejos.is_empty() && o.confirmar(&empaquetado::pregunta_archivar(&viejos, p.anteriores, p.conservar_anterior), true)? {
        for h in empaquetado::archivar_anteriores(&viejos, Path::new(p.anteriores), p.conservar_anterior, |n| (p.version_de_nombre)(n).is_some())? {
            info(h);
        }
    }
    Ok(Estado::Hecha)
}

// ── SVN ─────────────────────────────────────────────────────────────────────

pub fn commitear(exe: &Path, copia: &Path, rutas: &[PathBuf], mensaje: &str, generados: &mut Vec<String>) -> Result<Estado> {
    let (rev, salida) = svn::commit(exe, copia, rutas, mensaje)?;
    match rev {
        Some(r) => ok(format!("Commit SVN realizado: revisión {r}")),
        None => ok(format!("Commit SVN realizado\n{}", salida.trim())),
    }
    generados.push(format!("SVN: {}", rev.map_or("commit realizado".to_owned(), |r| format!("revisión {r}"))));
    Ok(Estado::Hecha)
}

pub fn commitear_con_tortoise(exe: &Path, rutas: &[PathBuf], mensaje: &str) -> Result<Estado> {
    svn::commit_tortoise(exe, rutas, mensaje)?;
    aviso("TortoiseSVN se cerró: la herramienta no puede verificar si se hizo el commit; revisalo.");
    Ok(Estado::Hecha)
}
