//! Versión de Mantis Web (`<Version>` del csproj), nombres de ZIP y armado del ZIP.
//!
//! La versión tiene tres números como la de Win (`Comun.ContAgro.Revisión`, ej. 59.2052.1) y vive en un
//! único lugar: `<Version>` de `MantisWeb.csproj`. El ZIP se llama `MantisWeb 59.2052.1.zip`.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use indicatif::{ProgressBar, ProgressStyle};
use regex::bytes::Regex as RegexBytes;
use regex::Regex;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::winforms::empaquetado::fecha_zip;
use crate::winforms::version::Version;

fn re_version() -> RegexBytes {
    RegexBytes::new(r"(<Version>)([^<]*)(</Version>)").unwrap()
}

/// Lee `<Version>` del csproj (debe aparecer una sola vez y tener tres números).
pub fn leer_version(contenido: &[u8]) -> Result<Version> {
    let re = re_version();
    let mut it = re.captures_iter(contenido);
    let c = it.next().ok_or_else(|| anyhow!("No se encontró <Version> en el csproj"))?;
    if it.next().is_some() {
        bail!("<Version> aparece más de una vez en el csproj");
    }
    let texto = std::str::from_utf8(&c[2])?.trim().to_owned();
    if texto.matches('.').count() != 2 {
        bail!("La versión del csproj '{texto}' no tiene el formato Comun.ContAgro.Revisión");
    }
    Version::parsear(&texto)
}

/// Reemplaza el valor de `<Version>` sin tocar nada más del archivo.
pub fn aplicar_version(contenido: &[u8], v: Version) -> Result<Vec<u8>> {
    leer_version(contenido)?;
    let texto = v.to_string();
    Ok(re_version()
        .replace(contenido, |c: &regex::bytes::Captures| {
            let mut r = c[1].to_vec();
            r.extend_from_slice(texto.as_bytes());
            r.extend_from_slice(&c[3]);
            r
        })
        .into_owned())
}

/// "MantisWeb 59.2052.1.zip"
pub fn nombre_zip(v: Version) -> String {
    format!("MantisWeb {v}.zip")
}

/// "MantisWeb 59.2052.1" (carpeta de trabajo)
pub fn nombre_carpeta(v: Version) -> String {
    format!("MantisWeb {v}")
}

pub fn version_de_nombre_zip(nombre: &str) -> Option<Version> {
    let re = Regex::new(r"^(?i)MantisWeb (\d+)\.(\d+)\.(\d+)\.zip$").unwrap();
    let c = re.captures(nombre)?;
    Some(Version::nueva(c[1].parse().ok()?, c[2].parse().ok()?, c[3].parse().ok()?))
}

/// Los `MantisWeb M.B.R.zip` de la carpeta (los demás archivos de Dropbox se ignoran), de menor a mayor.
pub fn listar_zips(carpeta: &Path) -> Result<Vec<(Version, PathBuf)>> {
    let mut v = Vec::new();
    for e in fs::read_dir(carpeta).with_context(|| format!("No se pudo leer la carpeta {}", carpeta.display()))?.flatten() {
        if e.path().is_file() {
            if let Some(ver) = version_de_nombre_zip(&e.file_name().to_string_lossy()) {
                v.push((ver, e.path()));
            }
        }
    }
    v.sort();
    Ok(v)
}

/// Extensiones que ya vienen comprimidas: recomprimirlas no ahorra nada y cuesta tiempo.
fn ya_comprimido(nombre: &str) -> bool {
    let n = nombre.to_ascii_lowercase();
    [".gz", ".br", ".zip", ".png", ".jpg", ".jpeg", ".webp", ".woff", ".woff2", ".7z", ".nupkg"].iter().any(|e| n.ends_with(e))
}

/// ZIP con el contenido de `carpeta` en la raíz (sin carpeta contenedora) y sus subcarpetas. Lo ya comprimido
/// se guarda sin recomprimir; el resto, con deflate al `nivel` indicado. Conserva las fechas.
pub fn crear_zip(carpeta: &Path, zip_destino: &Path, nivel: i64) -> Result<usize> {
    let mut entradas: Vec<(PathBuf, String, bool)> = Vec::new();
    for e in WalkDir::new(carpeta).min_depth(1).sort_by_file_name() {
        let e = e?;
        let rel = e.path().strip_prefix(carpeta)?;
        let nombre = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
        entradas.push((e.path().to_path_buf(), nombre, e.file_type().is_dir()));
    }
    let archivos = entradas.iter().filter(|e| !e.2).count();
    let pb = ProgressBar::new(archivos as u64);
    pb.set_style(ProgressStyle::with_template("    {bar:30.cyan/blue} {pos}/{len} archivos").unwrap());
    let mut zw = ZipWriter::new(BufWriter::new(File::create(zip_destino).with_context(|| format!("No se pudo crear {}", zip_destino.display()))?));
    let nivel = nivel.clamp(1, 9);
    for (ruta, nombre, es_dir) in entradas {
        let mut op = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated).compression_level(Some(nivel));
        if ya_comprimido(&nombre) {
            op = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        }
        if let Some(f) = fs::metadata(&ruta).and_then(|m| m.modified()).ok().and_then(fecha_zip) {
            op = op.last_modified_time(f);
        }
        if es_dir {
            zw.add_directory(nombre, op)?;
        } else {
            zw.start_file(nombre, op)?;
            io::copy(&mut File::open(&ruta)?, &mut zw)?;
            pb.inc(1);
        }
    }
    zw.finish()?.flush()?;
    pb.finish_and_clear();
    Ok(archivos)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSPROJ: &str = "<Project><PropertyGroup>\r\n    <Version>59.2052.1</Version>\r\n    <Otra>x</Otra>\r\n</PropertyGroup></Project>";

    #[test]
    fn lee_y_cambia_solo_la_version() {
        assert_eq!(leer_version(CSPROJ.as_bytes()).unwrap(), Version::nueva(59, 2052, 1));
        let n = aplicar_version(CSPROJ.as_bytes(), Version::nueva(59, 2053, 1)).unwrap();
        assert_eq!(String::from_utf8(n).unwrap(), CSPROJ.replace("59.2052.1", "59.2053.1"));
        assert!(leer_version(b"<Project/>").is_err());
        assert!(leer_version(b"<Version>1.2.3.4</Version>").is_err());
    }

    #[test]
    fn nombres_de_zip() {
        let v = Version::nueva(59, 2052, 2);
        assert_eq!(nombre_zip(v), "MantisWeb 59.2052.2.zip");
        assert_eq!(version_de_nombre_zip("MantisWeb 59.2052.2.zip"), Some(v));
        assert_eq!(version_de_nombre_zip("Version 59.2052.2.zip"), None);
        assert_eq!(version_de_nombre_zip("Agente.zip"), None);
    }

    #[test]
    fn zip_con_subcarpetas_y_sin_recomprimir_lo_comprimido() {
        let t = tempfile::tempdir().unwrap();
        let c = t.path().join("c");
        fs::create_dir_all(c.join("wwwroot/vue")).unwrap();
        fs::write(c.join("MantisWeb.dll"), vec![b'a'; 10_000]).unwrap();
        fs::write(c.join("wwwroot/vue/app.js.br"), b"comprimido").unwrap();
        let z = t.path().join("x.zip");
        assert_eq!(crear_zip(&c, &z, 9).unwrap(), 2);
        let mut zip = zip::ZipArchive::new(File::open(&z).unwrap()).unwrap();
        assert_eq!(zip.by_name("wwwroot/vue/app.js.br").unwrap().compression(), CompressionMethod::Stored);
        assert_eq!(zip.by_name("MantisWeb.dll").unwrap().compression(), CompressionMethod::Deflated);
        assert!(zip.by_name("MantisWeb.dll").unwrap().compressed_size() < 1000);
    }
}
