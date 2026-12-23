//! Búsqueda de backups de Mantis en una carpeta (Dropbox o una carpeta local).
//!
//! Los backups de Mantis se nombran de dos formas:
//!   20261113_071131_Mantis_Comun_0047.zip            (backup automático / manual)
//!   20261112_071107_Mantis_ContAgro_0047_0001.zip
//!   Mantis_Comun_0001_20260913_000002.zip            (variante con fecha al final)
//! y pueden venir como .zip (con un backup adentro), .bck / .bak o sin extensión.
//! Del nombre se saca: cliente (NNNN), tipo (Comun / ContAgro) y número de ContAgro (EEEE).
//!
//! Además está el backup completo que genera Mantis (un "paquete"):
//!   Talano Hermanos S.R.L._0021__Bck_20261209_111214.zip
//! que trae adentro varias bases del cliente, cada una con su nombre de siempre
//! (20261209_111219_Mantis_Comun_0021, 20261209_111214_Mantis_Contagro_0021_0001, ...).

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
    /// Si el backup viene dentro de un paquete (`ruta` es el zip del paquete): el nombre del
    /// archivo dentro del zip que corresponde a esta base.
    pub en_zip: Option<String>,
}

/// Backup completo de Mantis: `<Razón social>_NNNN__Bck_AAAAMMDD_HHMMSS.zip`, con varias bases adentro.
#[derive(Debug, Clone)]
pub struct Paquete {
    pub ruta: PathBuf,
    pub cliente: String,
    /// Razón social que figura en el nombre del archivo.
    pub empresa: String,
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

    /// Ruta para mostrar: el archivo, y si viene de un paquete, qué parte del zip.
    pub fn describir_origen(&self, relativa_a: Option<&Path>) -> String {
        let ruta = relativa_a
            .and_then(|base| self.ruta.strip_prefix(base).ok())
            .unwrap_or(&self.ruta);
        match &self.en_zip {
            Some(entrada) => format!("{} → {}", ruta.display(), entrada),
            None => ruta.display().to_string(),
        }
    }
}

fn regex_paquete() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(.+?)_(\d{4})__Bck_(\d{8})_(\d{6})\.zip$").expect("regex válida")
    })
}

/// Interpreta el nombre de un paquete (backup completo de Mantis). `None` si no lo es.
fn interpretar_paquete(nombre: &str, ruta: PathBuf, meta: &std::fs::Metadata) -> Option<Paquete> {
    let c = regex_paquete().captures(nombre)?;
    let fecha = NaiveDateTime::parse_from_str(&format!("{}{}", &c[3], &c[4]), "%Y%m%d%H%M%S").ok()?;
    Some(Paquete {
        ruta,
        cliente: c[2].to_string(),
        empresa: c[1].trim().to_string(),
        fecha,
        tamanio: meta.len(),
    })
}

/// Abre el zip del paquete y devuelve un backup por cada base que trae adentro.
/// Ojo: si el archivo está "solo en línea" en Dropbox, abrirlo hace que Dropbox lo descargue.
pub fn contenido_paquete(p: &Paquete) -> Result<Vec<Backup>> {
    let archivo = std::fs::File::open(&p.ruta)
        .with_context(|| format!("No se pudo abrir el paquete {}", p.ruta.display()))?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(archivo))
        .with_context(|| format!("{} no es un zip válido o está dañado", p.ruta.display()))?;
    let mut bases = Vec::new();
    for i in 0..zip.len() {
        let e = zip.by_index(i)?;
        if !e.is_file() {
            continue;
        }
        let nombre_completo = e.name().to_string();
        let nombre = nombre_completo.rsplit(['/', '\\']).next().unwrap_or(&nombre_completo);
        let Some((cliente, tipo, fecha)) = interpretar_nombre(nombre) else { continue };
        bases.push(Backup {
            ruta: p.ruta.clone(),
            cliente,
            tipo,
            fecha: fecha.unwrap_or(p.fecha),
            tamanio: e.size(),
            en_zip: Some(nombre_completo),
        });
    }
    if bases.is_empty() {
        bail!(
            "El paquete {} no trae ninguna base reconocible (se esperan archivos Mantis_Comun_NNNN / Mantis_ContAgro_NNNN_EEEE adentro).",
            p.ruta.display()
        );
    }
    // Comun primero, después las ContAgro en orden
    bases.sort_by(|a, b| a.tipo.cmp(&b.tipo));
    Ok(bases)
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

pub fn es_candidato_backup(nombre: &str) -> bool {
    let n = nombre.to_ascii_lowercase();
    n.ends_with(".zip")
        || n.ends_with(".bck")
        || n.ends_with(".bak")
        || (Path::new(nombre).extension().is_none() && n.contains("mantis_"))
}

/// Del nombre de un backup saca (cliente, tipo, fecha si el nombre la trae).
/// `None` si no sigue la convención de Mantis (o es una ContAgro sin número de empresa).
fn interpretar_nombre(nombre: &str) -> Option<(String, TipoBase, Option<NaiveDateTime>)> {
    let c = regex_backup().captures(nombre)?;
    let tipo = if c[3].eq_ignore_ascii_case("comun") {
        TipoBase::Comun
    } else {
        TipoBase::ContAgro(c.get(5)?.as_str().parse::<u16>().ok()?)
    };
    let fecha = c
        .get(1)
        .zip(c.get(2))
        .or_else(|| c.get(6).zip(c.get(7)))
        .and_then(|(d, h)| {
            NaiveDateTime::parse_from_str(&format!("{}{}", d.as_str(), h.as_str()), "%Y%m%d%H%M%S").ok()
        });
    Some((c[4].to_string(), tipo, fecha))
}

/// Interpreta el nombre de un archivo de backup. `None` si no sigue la convención de Mantis.
fn interpretar(nombre: &str, ruta: PathBuf, meta: &std::fs::Metadata) -> Option<Backup> {
    let (cliente, tipo, fecha) = interpretar_nombre(nombre)?;
    // Fecha: la del nombre del archivo; si no tiene, la de modificación.
    let fecha = fecha.unwrap_or_else(|| {
        meta.modified()
            .map(|t| DateTime::<Local>::from(t).naive_local())
            .unwrap_or_default()
    });
    Some(Backup {
        ruta,
        cliente,
        tipo,
        fecha,
        tamanio: meta.len(),
        en_zip: None,
    })
}

/// Resultado de recorrer una carpeta.
pub struct Escaneo {
    /// Backups sueltos reconocidos (una base cada uno).
    pub backups: Vec<Backup>,
    /// Backups completos de Mantis (varias bases por zip), sin abrir.
    pub paquetes: Vec<Paquete>,
    /// Candidatos (.zip/.bck/.bak o Mantis sin extensión) cuyo nombre no se pudo interpretar.
    pub ignorados: Vec<PathBuf>,
}

/// Recorre `carpeta` y devuelve los backups y paquetes reconocidos (filtrando por cliente si se indica).
fn escanear(carpeta: &Path, cliente: Option<&str>, donde: &str) -> Escaneo {
    let spinner = ProgressBar::new_spinner();
    spinner.set_style(
        ProgressStyle::with_template("  {spinner:.cyan} {msg}")
            .unwrap()
            .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✔"]),
    );
    spinner.enable_steady_tick(Duration::from_millis(80));
    let de_quien = cliente.map(|c| format!(" del cliente {c}")).unwrap_or_default();

    let mut backups = Vec::new();
    let mut paquetes: Vec<Paquete> = Vec::new();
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
                    backups.len() + paquetes.len()
                ));
            }
            continue;
        }
        let nombre = entrada.file_name().to_string_lossy().into_owned();
        if !es_candidato_backup(&nombre) {
            continue;
        }
        let Ok(meta) = entrada.metadata() else { continue };
        if let Some(p) = interpretar_paquete(&nombre, entrada.path().to_path_buf(), &meta) {
            if cliente.map_or(true, |c| p.cliente == c) {
                paquetes.push(p);
            }
            continue;
        }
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

    let de_paquetes = if paquetes.is_empty() {
        String::new()
    } else {
        format!(" y {} backup(s) completo(s)", paquetes.len())
    };
    spinner.finish_with_message(format!(
        "Búsqueda terminada: {carpetas} carpetas revisadas, {} backups{de_paquetes}{de_quien}",
        backups.len()
    ));
    Escaneo { backups, paquetes, ignorados }
}

pub struct ResultadoBusqueda {
    pub comun: Option<Backup>,
    /// Último backup de cada ContAgro, por número de empresa.
    pub contagros: BTreeMap<u16, Backup>,
    pub archivos_encontrados: usize,
    /// Avisos para mostrar (por ejemplo, un paquete que no se pudo abrir).
    pub avisos: Vec<String>,
}

/// Último backup de la Comun y de cada ContAgro de un cliente.
/// De los backups completos (paquetes) se abre solo el más nuevo: abrir un zip "solo en línea"
/// hace que Dropbox lo descargue entero, y puede haber muchos viejos.
pub fn buscar_backups(carpeta: &Path, cliente: &str) -> Result<ResultadoBusqueda> {
    let e = escanear(carpeta, Some(cliente), "Dropbox");
    Ok(resumir_cliente(&e, cliente))
}

/// Todos los backups de Dropbox, de cualquier cliente (para elegir varios clientes de una lista).
pub fn escanear_dropbox(carpeta: &Path) -> Escaneo {
    escanear(carpeta, None, "Dropbox")
}

/// Último backup de la Comun y de cada ContAgro de `cliente` dentro de un escaneo ya hecho.
pub fn resumir_cliente(e: &Escaneo, cliente: &str) -> ResultadoBusqueda {
    let mut backups: Vec<Backup> = e.backups.iter().filter(|b| b.cliente == cliente).cloned().collect();
    let mut avisos = Vec::new();
    if let Some(p) = e.paquetes.iter().filter(|p| p.cliente == cliente).max_by_key(|p| p.fecha) {
        let spinner = ProgressBar::new_spinner();
        spinner.set_style(ProgressStyle::with_template("  {spinner:.cyan} {msg}").unwrap());
        spinner.enable_steady_tick(Duration::from_millis(80));
        spinner.set_message(format!(
            "Leyendo el backup completo {} (si está solo en línea, Dropbox lo descarga primero)...",
            p.ruta.file_name().unwrap_or_default().to_string_lossy()
        ));
        match contenido_paquete(p) {
            Ok(bases) => {
                spinner.finish_and_clear();
                backups.extend(bases.into_iter().filter(|b| b.cliente == cliente));
            }
            Err(e) => {
                spinner.finish_and_clear();
                avisos.push(format!("No se pudo leer el backup completo {}: {e:#}", p.ruta.display()));
            }
        }
    }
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
    ResultadoBusqueda {
        comun,
        contagros,
        archivos_encontrados: encontrados,
        avisos,
    }
}

/// Todo lo que hay en una carpeta local (cualquier cliente). Backups ordenados por cliente, tipo y
/// fecha (más nuevo primero); paquetes por cliente y fecha (más nuevo primero).
pub fn listar_backups(carpeta: &Path) -> Escaneo {
    let mut e = escanear(carpeta, None, &carpeta.display().to_string());
    e.backups.sort_by(|a, b| {
        a.cliente
            .cmp(&b.cliente)
            .then(a.tipo.cmp(&b.tipo))
            .then(b.fecha.cmp(&a.fecha))
    });
    e.paquetes.sort_by(|a, b| a.cliente.cmp(&b.cliente).then(b.fecha.cmp(&a.fecha)));
    e
}

/// Un archivo elegido para restaurar: un backup suelto o un backup completo (paquete).
pub enum Archivo {
    Suelto(Backup),
    Paquete(Paquete),
}

/// Interpreta un archivo puntual (opción --archivo).
pub fn analizar_archivo(ruta: &Path) -> Result<Archivo> {
    let meta = std::fs::metadata(ruta).with_context(|| format!("No se encontró el archivo {}", ruta.display()))?;
    if !meta.is_file() {
        bail!("{} no es un archivo", ruta.display());
    }
    let nombre = ruta.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if let Some(p) = interpretar_paquete(&nombre, ruta.to_path_buf(), &meta) {
        return Ok(Archivo::Paquete(p));
    }
    match interpretar(&nombre, ruta.to_path_buf(), &meta) {
        Some(b) => Ok(Archivo::Suelto(b)),
        None => bail!(
            "No se reconoce el nombre '{nombre}'. Tiene que seguir la convención de Mantis para saber a qué base va:\n      \
             Mantis_Comun_NNNN o Mantis_ContAgro_NNNN_EEEE, sin extensión o con .zip/.bck/.bak, con fecha opcional\n      \
             al principio (AAAAMMDD_HHMMSS_...) o al final (..._AAAAMMDD_HHMMSS),\n      \
             o un backup completo de Mantis: <Razón social>_NNNN__Bck_AAAAMMDD_HHMMSS.zip."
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

        let Escaneo { backups: lista, ignorados, paquetes } = listar_backups(carpeta.path());
        assert!(ignorados.is_empty());
        assert!(paquetes.is_empty());
        assert_eq!(lista.len(), 2);
        assert_eq!(lista[0].ruta, comun);
        assert_eq!(lista[1].ruta, contagro);
        assert_eq!(lista[0].nombre_base(), "Mantis_Comun_0170");
        assert_eq!(lista[1].nombre_base(), "Mantis_ContAgro_0170_0004");
        assert_eq!(lista[0].fecha.to_string(), "2026-11-27 04:11:27");
        assert_eq!(lista[1].fecha.to_string(), "2026-11-27 04:11:21");
        for b in &lista {
            assert!(!b.es_zip());
            let Archivo::Suelto(directo) = analizar_archivo(&b.ruta).unwrap() else {
                panic!("esperaba un backup suelto")
            };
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

    /// Arma un zip como el backup completo que genera Mantis, con las entradas dadas.
    fn crear_paquete(ruta: &Path, entradas: &[&str]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(ruta).unwrap());
        for nombre in entradas {
            zip.start_file(*nombre, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, b"backup de prueba").unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn reconoce_backups_completos_de_mantis() {
        let carpeta = tempfile::tempdir().unwrap();
        let paquete = carpeta.path().join("Talano Hermanos S.R.L._0021__Bck_20261209_111214.zip");
        crear_paquete(
            &paquete,
            &["20261209_111214_Mantis_Contagro_0021_0001", "20261209_111219_Mantis_Comun_0021", "leeme.txt"],
        );

        // Carpeta local: el paquete aparece como tal, sin abrirlo, y no como ignorado
        let e = listar_backups(carpeta.path());
        assert!(e.backups.is_empty());
        assert!(e.ignorados.is_empty());
        assert_eq!(e.paquetes.len(), 1);
        let p = &e.paquetes[0];
        assert_eq!(p.cliente, "0021");
        assert_eq!(p.empresa, "Talano Hermanos S.R.L.");
        assert_eq!(p.fecha.to_string(), "2026-12-09 11:12:14");

        // Contenido: Comun primero, cada una apunta a su archivo dentro del zip
        let bases = contenido_paquete(p).unwrap();
        assert_eq!(bases.len(), 2);
        assert_eq!(bases[0].nombre_base(), "Mantis_Comun_0021");
        assert_eq!(bases[0].en_zip.as_deref(), Some("20261209_111219_Mantis_Comun_0021"));
        assert_eq!(bases[1].nombre_base(), "Mantis_ContAgro_0021_0001");
        assert_eq!(bases[1].en_zip.as_deref(), Some("20261209_111214_Mantis_Contagro_0021_0001"));
        assert!(bases.iter().all(|b| b.ruta == paquete && b.es_zip()));

        // --archivo con el paquete
        assert!(matches!(analizar_archivo(&paquete).unwrap(), Archivo::Paquete(_)));

        // Dropbox: el paquete más nuevo compite con los backups sueltos por fecha
        std::fs::write(carpeta.path().join("20261201_000000_Mantis_Comun_0021.bak"), b"viejo").unwrap();
        let r = buscar_backups(carpeta.path(), "0021").unwrap();
        assert!(r.avisos.is_empty());
        assert_eq!(r.comun.as_ref().unwrap().en_zip.as_deref(), Some("20261209_111219_Mantis_Comun_0021"));
        assert_eq!(r.contagros[&1].ruta, paquete);
        let reciente = carpeta.path().join("20261210_000000_Mantis_Comun_0021.bak");
        std::fs::write(&reciente, b"nuevo").unwrap();
        let r = buscar_backups(carpeta.path(), "0021").unwrap();
        assert_eq!(r.comun.unwrap().ruta, reciente);

        // Un zip cualquiera con "__Bck_" pero de otro cliente no se mezcla
        assert_eq!(buscar_backups(carpeta.path(), "0047").unwrap().archivos_encontrados, 0);

        // Varios clientes: un solo escaneo de Dropbox y el resumen de cada uno da lo mismo
        std::fs::write(carpeta.path().join("Mantis_ContAgro_0047_0002.bak"), b"x").unwrap();
        let todo = escanear_dropbox(carpeta.path());
        let r21 = resumir_cliente(&todo, "0021");
        assert_eq!(r21.comun.unwrap().ruta, reciente);
        assert_eq!(r21.contagros[&1].ruta, paquete);
        let r47 = resumir_cliente(&todo, "0047");
        assert!(r47.comun.is_none());
        assert_eq!(r47.contagros.keys().copied().collect::<Vec<_>>(), vec![2]);
    }
}
