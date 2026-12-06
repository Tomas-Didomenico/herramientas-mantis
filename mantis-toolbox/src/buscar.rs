//! Búsqueda de backups de Mantis en una carpeta (Dropbox o una carpeta local).
//!
//! Los backups de Mantis se nombran de dos formas:
//!   20261113_071131_Mantis_Comun_0047.zip            (backup automático / manual)
//!   20261112_071107_Mantis_ContAgro_0047_0001.zip
//!   Mantis_Comun_0001_20260913_000002.zip            (variante con fecha al final)
//! y pueden venir como .zip (con un backup adentro), .bck / .bak o sin extensión.
//! Del nombre se saca: cliente (NNNN), tipo (Comun / ContAgro) y número de ContAgro (EEEE).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, NaiveDateTime};
use indicatif::{ProgressBar, ProgressStyle};
use regex::Regex;
use walkdir::WalkDir;

/// Profundidad máxima de búsqueda
/// (ej: Dropbox\BackupAutomaticoClientes\Backup Automatico 0047\Jueves\archivo.zip = 4).
const PROFUNDIDAD_MAXIMA: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TipoBase {
    Comun,
    ContAgro(u16),
}

#[derive(Debug, Clone)]
pub struct Backup {
    pub ruta: PathBuf,
    /// Número de cliente (4 dígitos) sacado del nombre del archivo.
    pub cliente: String,
    pub tipo: TipoBase,
    pub fecha: NaiveDateTime,
    pub tamanio: u64,
}

impl Backup {
    pub fn es_zip(&self) -> bool {
        self.ruta
            .extension()
            .map(|e| e.eq_ignore_ascii_case("zip"))
            .unwrap_or(false)
    }

    /// Base de datos donde se restaura este backup.
    pub fn nombre_base(&self) -> String {
        match self.tipo {
            TipoBase::Comun => format!("Mantis_Comun_{}", self.cliente),
            TipoBase::ContAgro(emp) => format!("Mantis_ContAgro_{}_{emp:04}", self.cliente),
        }
    }

    /// "Comun" / "ContAgro 2"
    pub fn describir_tipo(&self) -> String {
        match self.tipo {
            TipoBase::Comun => "Comun".into(),
            TipoBase::ContAgro(emp) => format!("ContAgro {emp}"),
        }
    }
}

fn regex_backup() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:(\d{8})_(\d{6})_)?Mantis_(Comun|ContAgro)_(\d{4})(?:_(\d{4}))?(?:_(\d{8})_(\d{6}))?(?:\.(zip|bck|bak))?$",
        )
        .expect("regex válida")
    })
}

fn es_candidato_backup(nombre: &str) -> bool {
    let n = nombre.to_ascii_lowercase();
    n.ends_with(".zip")
        || n.ends_with(".bck")
        || n.ends_with(".bak")
        || (Path::new(nombre).extension().is_none() && n.contains("mantis_"))
}

/// Interpreta el nombre de un archivo de backup. `None` si no sigue la convención de Mantis
/// (o es una ContAgro sin número de empresa).
fn interpretar(nombre: &str, ruta: PathBuf, meta: &std::fs::Metadata) -> Option<Backup> {
    let c = regex_backup().captures(nombre)?;
    let tipo = if c[3].eq_ignore_ascii_case("comun") {
        TipoBase::Comun
    } else {
        TipoBase::ContAgro(c.get(5)?.as_str().parse::<u16>().ok()?)
    };
    // Fecha: la del nombre del archivo; si no tiene, la de modificación.
    let fecha = c
        .get(1)
        .zip(c.get(2))
        .or_else(|| c.get(6).zip(c.get(7)))
        .and_then(|(d, h)| {
            NaiveDateTime::parse_from_str(&format!("{}{}", d.as_str(), h.as_str()), "%Y%m%d%H%M%S").ok()
        })
        .unwrap_or_else(|| {
            meta.modified()
                .map(|t| DateTime::<Local>::from(t).naive_local())
                .unwrap_or_default()
        });
    Some(Backup {
        ruta,
        cliente: c[4].to_string(),
        tipo,
        fecha,
        tamanio: meta.len(),
    })
}

/// Recorre `carpeta` y devuelve los backups reconocidos (filtrando por cliente si se indica)
/// y los candidatos (.zip/.bck/.bak o Mantis sin extensión) cuyo nombre no se pudo interpretar.
fn escanear(carpeta: &Path, cliente: Option<&str>, donde: &str) -> (Vec<Backup>, Vec<PathBuf>) {
    let spinner = ProgressBar::new_spinner();
    spinner.set_style(
        ProgressStyle::with_template("  {spinner:.cyan} {msg}")
            .unwrap()
            .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✔"]),
    );
    spinner.enable_steady_tick(Duration::from_millis(80));
    let de_quien = cliente.map(|c| format!(" del cliente {c}")).unwrap_or_default();

    let mut backups = Vec::new();
    let mut ignorados = Vec::new();
    let mut carpetas = 0usize;

    let walker = WalkDir::new(carpeta)
        .max_depth(PROFUNDIDAD_MAXIMA)
        .into_iter()
        // Saltear carpetas ocultas / internas (.dropbox.cache, etc.)
        .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'));

    for entrada in walker {
        // Carpetas sin permiso o que desaparecen mientras recorremos: se ignoran.
        let Ok(entrada) = entrada else { continue };
        if entrada.file_type().is_dir() {
            carpetas += 1;
            if carpetas % 50 == 0 {
                spinner.set_message(format!(
                    "Buscando backups{de_quien} en {donde}... ({carpetas} carpetas revisadas, {} backups)",
                    backups.len()
                ));
            }
            continue;
        }
        let nombre = entrada.file_name().to_string_lossy().into_owned();
        if !es_candidato_backup(&nombre) {
            continue;
        }
        let Ok(meta) = entrada.metadata() else { continue };
        match interpretar(&nombre, entrada.path().to_path_buf(), &meta) {
            Some(b) if cliente.map_or(true, |c| b.cliente == c) => backups.push(b),
            Some(_) => {}
            // Los .zip sueltos son muy comunes en Dropbox: solo se informan los .bck/.bak
            // o los archivos que mencionan "Mantis" en el nombre.
            None if cliente.is_none()
                && (!nombre.to_ascii_lowercase().ends_with(".zip")
                    || nombre.to_ascii_lowercase().contains("mantis")) =>
            {
                ignorados.push(entrada.into_path())
            }
            None => {}
        }
    }

    spinner.finish_with_message(format!(
        "Búsqueda terminada: {carpetas} carpetas revisadas, {} backups{de_quien}",
        backups.len()
    ));
    (backups, ignorados)
}

pub struct ResultadoBusqueda {
    pub comun: Option<Backup>,
    /// Último backup de cada ContAgro, por número de empresa.
    pub contagros: BTreeMap<u16, Backup>,
    pub archivos_encontrados: usize,
}

/// Último backup de la Comun y de cada ContAgro de un cliente.
pub fn buscar_backups(carpeta: &Path, cliente: &str) -> Result<ResultadoBusqueda> {
    let (backups, _) = escanear(carpeta, Some(cliente), "Dropbox");
    let encontrados = backups.len();
    let mut comun: Option<Backup> = None;
    let mut contagros: BTreeMap<u16, Backup> = BTreeMap::new();
    for b in backups {
        match b.tipo {
            TipoBase::Comun => {
                if comun.as_ref().map_or(true, |c| b.fecha > c.fecha) {
                    comun = Some(b);
                }
            }
            TipoBase::ContAgro(emp) => {
                let ranura = contagros.entry(emp).or_insert_with(|| b.clone());
                if b.fecha > ranura.fecha {
                    *ranura = b;
                }
            }
        }
    }
    Ok(ResultadoBusqueda {
        comun,
        contagros,
        archivos_encontrados: encontrados,
    })
}

/// Todos los backups de una carpeta local (cualquier cliente), ordenados por cliente, tipo y
/// fecha (más nuevo primero). También devuelve los archivos con nombre no reconocido.
pub fn listar_backups(carpeta: &Path) -> (Vec<Backup>, Vec<PathBuf>) {
    let (mut backups, ignorados) = escanear(carpeta, None, &carpeta.display().to_string());
    backups.sort_by(|a, b| {
        a.cliente
            .cmp(&b.cliente)
            .then(a.tipo.cmp(&b.tipo))
            .then(b.fecha.cmp(&a.fecha))
    });
    (backups, ignorados)
}

/// Interpreta un archivo puntual (opción --archivo).
pub fn analizar_archivo(ruta: &Path) -> Result<Backup> {
    let meta = std::fs::metadata(ruta).with_context(|| format!("No se encontró el archivo {}", ruta.display()))?;
    if !meta.is_file() {
        bail!("{} no es un archivo", ruta.display());
    }
    let nombre = ruta.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match interpretar(&nombre, ruta.to_path_buf(), &meta) {
        Some(b) => Ok(b),
        None => bail!(
            "No se reconoce el nombre '{nombre}'. Tiene que seguir la convención de Mantis para saber a qué base va:\n      \
             Mantis_Comun_NNNN o Mantis_ContAgro_NNNN_EEEE, sin extensión o con .zip/.bck/.bak, con fecha opcional\n      \
             al principio (AAAAMMDD_HHMMSS_...) o al final (..._AAAAMMDD_HHMMSS)."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probar(nombre: &str) -> Option<(String, TipoBase)> {
        let meta = std::fs::metadata(std::env::current_exe().unwrap()).unwrap();
        interpretar(nombre, PathBuf::from(nombre), &meta).map(|b| (b.nombre_base(), b.tipo))
    }

    #[test]
    fn detecta_tipo_cliente_y_contagro() {
        assert_eq!(
            probar("20261113_071131_Mantis_Comun_0047.zip"),
            Some(("Mantis_Comun_0047".into(), TipoBase::Comun))
        );
        assert_eq!(
            probar("20261112_071107_Mantis_ContAgro_0047_0001.zip"),
            Some(("Mantis_ContAgro_0047_0001".into(), TipoBase::ContAgro(1)))
        );
        assert_eq!(
            probar("Mantis_ContAgro_0047_0002_20261123_160002.BAK"),
            Some(("Mantis_ContAgro_0047_0002".into(), TipoBase::ContAgro(2)))
        );
        assert_eq!(
            probar("mantis_comun_0122.bck"),
            Some(("Mantis_Comun_0122".into(), TipoBase::Comun))
        );
        assert_eq!(probar("Mantis_ContAgro_0047.zip"), None); // falta el número de ContAgro
        assert_eq!(probar("backup_viejo.bak"), None);
    }

    #[test]
    fn reconoce_backups_sin_extension() {
        for nombre in [
            "20261127_041127_Mantis_Comun_0170",
            "Mantis_Comun_0170_20261127_041127",
            "mantis_comun_0170",
        ] {
            assert_eq!(
                probar(nombre),
                Some(("Mantis_Comun_0170".into(), TipoBase::Comun)),
                "{nombre}"
            );
        }
        for nombre in [
            "20261127_041121_Mantis_Contagro_0170_0004",
            "Mantis_ContAgro_0170_0004_20261127_041121",
            "MANTIS_CONTAGRO_0170_0004",
        ] {
            assert_eq!(
                probar(nombre),
                Some(("Mantis_ContAgro_0170_0004".into(), TipoBase::ContAgro(4))),
                "{nombre}"
            );
        }
        for nombre in [
            "Mantis_ContAgro_0170",
            "Mantis_Comun_0170.txt",
            "Mantis_Comun_0170.zip.parcial",
            "notas",
        ] {
            assert_eq!(probar(nombre), None, "{nombre}");
        }
    }

    #[test]
    fn lista_y_analiza_los_archivos_sin_extension_de_la_captura() {
        let carpeta = tempfile::tempdir().unwrap();
        let comun = carpeta.path().join("20261127_041127_Mantis_Comun_0170");
        let contagro = carpeta.path().join("20261127_041121_Mantis_Contagro_0170_0004");
        for ruta in [&comun, &contagro] {
            std::fs::write(ruta, b"backup de prueba").unwrap();
        }
        for nombre in ["notas", "Mantis_Comun_0170.txt", "Mantis_Comun_0170.parcial"] {
            std::fs::write(carpeta.path().join(nombre), b"no es un backup").unwrap();
        }

        let (lista, ignorados) = listar_backups(carpeta.path());
        assert!(ignorados.is_empty());
        assert_eq!(lista.len(), 2);
        assert_eq!(lista[0].ruta, comun);
        assert_eq!(lista[1].ruta, contagro);
        assert_eq!(lista[0].nombre_base(), "Mantis_Comun_0170");
        assert_eq!(lista[1].nombre_base(), "Mantis_ContAgro_0170_0004");
        assert_eq!(lista[0].fecha.to_string(), "2026-11-27 04:11:27");
        assert_eq!(lista[1].fecha.to_string(), "2026-11-27 04:11:21");
        for b in &lista {
            assert!(!b.es_zip());
            let directo = analizar_archivo(&b.ruta).unwrap();
            assert_eq!(directo.nombre_base(), b.nombre_base());
            assert_eq!(directo.fecha, b.fecha);
        }

        // Dropbox usa el mismo escáner y debe elegir el backup más reciente por fecha.
        std::fs::write(
            carpeta.path().join("20261126_041127_Mantis_Comun_0170.bak"),
            b"backup anterior",
        )
        .unwrap();
        let resultado = buscar_backups(carpeta.path(), "0170").unwrap();
        assert_eq!(resultado.archivos_encontrados, 3);
        assert_eq!(resultado.comun.unwrap().ruta, comun);
        assert_eq!(resultado.contagros[&4].ruta, contagro);
        let otro_cliente = buscar_backups(carpeta.path(), "0047").unwrap();
        assert_eq!(otro_cliente.archivos_encontrados, 0);
    }
}
