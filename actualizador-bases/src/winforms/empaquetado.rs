//! Extracción del ZIP anterior, reemplazo de archivos y generación del ZIP plano de la versión.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Datelike, Local, Timelike};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub fn sha256_bytes(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

pub fn sha256_archivo(ruta: &Path) -> Result<String> {
    let mut f = File::open(ruta).with_context(|| format!("No se pudo abrir {}", ruta.display()))?;
    let mut h = Sha256::new();
    io::copy(&mut f, &mut h)?;
    Ok(h.finalize().iter().map(|x| format!("{x:02x}")).collect())
}

/// Extrae el ZIP en `destino` (que no debe existir o debe estar vacía). Rechaza cualquier entrada cuya
/// ruta salga de la carpeta (`..`, rutas absolutas, unidades). Devuelve la cantidad de archivos.
pub fn extraer_zip_seguro(zip_path: &Path, destino: &Path) -> Result<usize> {
    if destino.exists() && fs::read_dir(destino)?.next().is_some() {
        bail!("La carpeta de trabajo {} ya existe y no está vacía", destino.display());
    }
    fs::create_dir_all(destino).with_context(|| format!("No se pudo crear {}", destino.display()))?;
    let raiz = destino;
    let mut zip = ZipArchive::new(BufReader::new(File::open(zip_path).with_context(|| format!("No se pudo abrir {}", zip_path.display()))?))
        .with_context(|| format!("{} no es un zip válido", zip_path.display()))?;
    let mut n = 0;
    for i in 0..zip.len() {
        let mut e = zip.by_index(i)?;
        let Some(rel) = e.enclosed_name() else {
            bail!("El zip contiene una ruta insegura: '{}'", e.name());
        };
        let salida = raiz.join(&rel);
        if !salida.starts_with(raiz) {
            bail!("El zip intenta escribir fuera de la carpeta de destino: '{}'", e.name());
        }
        if e.is_dir() {
            fs::create_dir_all(&salida)?;
            continue;
        }
        if let Some(p) = salida.parent() {
            fs::create_dir_all(p)?;
        }
        let mut f = File::create(&salida).with_context(|| format!("No se pudo crear {}", salida.display()))?;
        io::copy(&mut e, &mut f).with_context(|| format!("Error extrayendo {}", e.name()))?;
        n += 1;
    }
    Ok(n)
}

/// Copia exacta (los bytes no se tocan). Sirve también para `Actualizacion.sql` → `Actualizacion.dll`.
pub fn copiar_exacto(origen: &Path, destino: &Path) -> Result<()> {
    fs::copy(origen, destino).with_context(|| format!("No se pudo copiar {} a {}", origen.display(), destino.display()))?;
    Ok(())
}

/// Hash de cada archivo de la carpeta (solo el primer nivel; el paquete es plano).
pub fn hashes_carpeta(carpeta: &Path) -> Result<BTreeMap<String, String>> {
    let mut m = BTreeMap::new();
    for e in fs::read_dir(carpeta).with_context(|| format!("No se pudo leer {}", carpeta.display()))?.flatten() {
        if e.path().is_file() {
            m.insert(e.file_name().to_string_lossy().into_owned(), sha256_archivo(&e.path())?);
        }
    }
    Ok(m)
}

/// Hash de cada archivo del ZIP (en memoria, de a uno).
pub fn hashes_zip(zip_path: &Path) -> Result<BTreeMap<String, String>> {
    let mut zip = ZipArchive::new(BufReader::new(File::open(zip_path)?))?;
    let mut m = BTreeMap::new();
    for i in 0..zip.len() {
        let mut e = zip.by_index(i)?;
        if e.is_file() {
            let mut h = Sha256::new();
            io::copy(&mut e, &mut h)?;
            m.insert(e.name().to_owned(), h.finalize().iter().map(|x| format!("{x:02x}")).collect());
        }
    }
    Ok(m)
}

#[derive(Debug, Default)]
pub struct Comparacion {
    pub nuevos: Vec<String>,
    pub modificados: Vec<String>,
    pub conservados: Vec<String>,
    pub eliminados: Vec<String>,
}

pub fn comparar(anterior: &BTreeMap<String, String>, nuevo: &BTreeMap<String, String>) -> Comparacion {
    let mut c = Comparacion::default();
    for (n, h) in nuevo {
        match anterior.get(n) {
            None => c.nuevos.push(n.clone()),
            Some(a) if a != h => c.modificados.push(n.clone()),
            Some(_) => c.conservados.push(n.clone()),
        }
    }
    c.eliminados = anterior.keys().filter(|n| !nuevo.contains_key(*n)).cloned().collect();
    c
}

fn fecha_zip(t: SystemTime) -> Option<zip::DateTime> {
    let d: DateTime<Local> = t.into();
    zip::DateTime::from_date_and_time(u16::try_from(d.year()).ok()?, d.month() as u8, d.day() as u8, d.hour() as u8, d.minute() as u8, d.second() as u8).ok()
}

/// ZIP plano (sin carpeta raíz) con los archivos del primer nivel de `carpeta`, conservando sus fechas.
pub fn crear_zip(carpeta: &Path, zip_destino: &Path) -> Result<()> {
    let mut archivos: Vec<PathBuf> = Vec::new();
    for e in fs::read_dir(carpeta)?.flatten() {
        let p = e.path();
        if p.is_dir() {
            bail!("La carpeta de la versión contiene una subcarpeta ({}): el paquete debe ser plano", p.display());
        }
        archivos.push(p);
    }
    archivos.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    let mut zw = ZipWriter::new(File::create(zip_destino).with_context(|| format!("No se pudo crear {}", zip_destino.display()))?);
    for p in archivos {
        let nombre = p.file_name().unwrap().to_string_lossy().into_owned();
        let mut op = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        if let Some(f) = fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(fecha_zip) {
            op = op.last_modified_time(f);
        }
        zw.start_file(nombre, op)?;
        let mut f = File::open(&p)?;
        io::copy(&mut f, &mut zw)?;
    }
    zw.finish()?.flush()?;
    Ok(())
}

/// Lee todo el ZIP (descomprime cada entrada) para comprobar su integridad. Devuelve la cantidad de archivos.
pub fn probar_zip(zip_path: &Path) -> Result<usize> {
    let mut zip = ZipArchive::new(BufReader::new(File::open(zip_path)?))?;
    let mut n = 0;
    for i in 0..zip.len() {
        let mut e = zip.by_index(i)?;
        io::copy(&mut e, &mut io::sink()).with_context(|| format!("Entrada dañada: {}", e.name()))?;
        n += 1;
    }
    Ok(n)
}

/// Mueve el ZIP temporal al destino definitivo, sin pisar uno existente salvo `reemplazar`.
pub fn mover_zip(tmp: &Path, destino: &Path, reemplazar: bool) -> Result<()> {
    if destino.exists() {
        if !reemplazar {
            bail!("Ya existe {}: no se sobrescribe sin autorización", destino.display());
        }
        fs::remove_file(destino)?;
    }
    if let Some(d) = destino.parent() {
        fs::create_dir_all(d)?;
    }
    // rename falla entre unidades distintas: en ese caso copiar + borrar
    if fs::rename(tmp, destino).is_err() {
        fs::copy(tmp, destino)?;
        fs::remove_file(tmp)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_de_prueba(ruta: &Path, entradas: &[(&str, &[u8])]) {
        let mut zw = ZipWriter::new(File::create(ruta).unwrap());
        for (n, c) in entradas {
            zw.start_file(*n, SimpleFileOptions::default()).unwrap();
            zw.write_all(c).unwrap();
        }
        zw.finish().unwrap();
    }

    #[test]
    fn rechaza_rutas_fuera_de_la_carpeta() {
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("malo.zip");
        zip_de_prueba(&z, &[("../fuera.txt", b"x")]);
        let dest = t.path().join("dest");
        assert!(extraer_zip_seguro(&z, &dest).is_err());
        assert!(!t.path().join("fuera.txt").exists());
    }

    #[test]
    fn extrae_arma_zip_plano_y_compara() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().join("base.zip");
        zip_de_prueba(&base, &[("a.dll", b"uno"), ("b.dll", b"dos")]);
        let carpeta = t.path().join("v");
        assert_eq!(extraer_zip_seguro(&base, &carpeta).unwrap(), 2);
        assert!(extraer_zip_seguro(&base, &carpeta).is_err(), "no pisa una carpeta con contenido");
        fs::write(carpeta.join("b.dll"), b"DOS").unwrap();
        fs::write(carpeta.join("c.dll"), b"tres").unwrap();
        let nuevo = t.path().join("Version 1.2.3.zip");
        crear_zip(&carpeta, &nuevo).unwrap();
        assert_eq!(probar_zip(&nuevo).unwrap(), 3);
        let c = comparar(&hashes_zip(&base).unwrap(), &hashes_zip(&nuevo).unwrap());
        assert_eq!((c.nuevos, c.modificados, c.conservados, c.eliminados), (vec!["c.dll".into()], vec!["b.dll".into()], vec!["a.dll".into()], vec![]));
        assert!(mover_zip(&nuevo, &base, false).is_err());
        assert_eq!(sha256_bytes(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn sql_como_dll_conserva_los_bytes() {
        let t = tempfile::tempdir().unwrap();
        let sql = t.path().join("Actualizacion.sql");
        let datos: Vec<u8> = vec![0xEF, 0xBB, 0xBF, b'a', b'\r', b'\n', 0xE1, 0x00];
        fs::write(&sql, &datos).unwrap();
        let dll = t.path().join("Actualizacion.dll");
        copiar_exacto(&sql, &dll).unwrap();
        assert_eq!(fs::read(dll).unwrap(), datos);
    }
}
