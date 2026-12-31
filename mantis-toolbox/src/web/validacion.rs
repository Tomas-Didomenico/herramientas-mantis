//! Validación de la carpeta publicada antes de comprimirla. Errores = bloquean; advertencias = se informan.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

use walkdir::WalkDir;
use zip::ZipArchive;

use crate::winforms::version::{file_version_de_pe, Version};

/// Lo que tiene que haber en un publish de Mantis Web (`wwwroot/vue/index.html` prueba que Vue compiló).
pub const REQUERIDOS: [&str; 7] = [
    "MantisWeb.dll",
    "MantisWeb.exe",
    "web.config",
    "wwwroot/vue/index.html",
    "FormatMigrator/MantisWeb.FormatMigrator.exe",
    "ScriptsActualizacion/ActualizacionComun.dll",
    "ScriptsActualizacion/Actualizacion.dll",
];

#[derive(Debug, Default)]
pub struct Informe {
    pub errores: Vec<String>,
    pub advertencias: Vec<String>,
}

impl Informe {
    pub fn ok(&self) -> bool {
        self.errores.is_empty()
    }
}

/// Archivos que nunca deben viajar (configuración local con credenciales, certificados, backups, fuentes de Node).
fn es_prohibido(nombre: &str) -> bool {
    let n = nombre.to_ascii_lowercase();
    n == "appsettings.json" || [".pfx", ".bak", ".bck", ".mdf", ".ldf", ".snk", ".suo", ".user"].iter().any(|e| n.ends_with(e))
}

fn nombres_zip(zip: &Path) -> Option<BTreeSet<String>> {
    let z = ZipArchive::new(BufReader::new(File::open(zip).ok()?)).ok()?;
    Some(z.file_names().filter(|n| !n.ends_with('/')).map(str::to_owned).collect())
}

fn re_hash() -> regex::Regex {
    regex::Regex::new(r"\.[a-z0-9]{10}\.").unwrap()
}

fn resumir(v: &[String]) -> String {
    let mut s = v.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
    if v.len() > 8 {
        s.push_str(&format!(" … (+{})", v.len() - 8));
    }
    s
}

pub fn validar_paquete(carpeta: &Path, version: Version, zip_anterior: Option<&Path>) -> Informe {
    let mut inf = Informe::default();
    for r in REQUERIDOS {
        if !carpeta.join(r).is_file() {
            inf.errores.push(format!("Falta {r}"));
        }
    }
    match fs::read(carpeta.join("MantisWeb.dll")) {
        // El FileVersion de un .NET con <Version>59.2052.1</Version> es 59.2052.1.0
        Ok(b) => match file_version_de_pe(&b) {
            Some(v) if (v.major, v.minor, v.build) == (version.minor, version.build, version.revision) => {}
            Some(v) => inf.errores.push(format!("MantisWeb.dll tiene versión {}.{}.{} y se eligió {version}", v.major, v.minor, v.build)),
            None => inf.errores.push("No se pudo leer la versión de MantisWeb.dll".into()),
        },
        Err(_) => {} // ya informado como faltante
    }
    if fs::read_dir(carpeta.join("playwright-browsers")).map_or(true, |mut d| d.next().is_none()) {
        inf.errores.push("playwright-browsers está vacío o no existe (el Chromium para PDF no se instaló)".into());
    }

    let mut actuales = BTreeSet::new();
    for e in WalkDir::new(carpeta).min_depth(1).into_iter().flatten() {
        let nombre = e.file_name().to_string_lossy().into_owned();
        let rel = e.path().strip_prefix(carpeta).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        if e.file_type().is_dir() {
            if nombre.eq_ignore_ascii_case("node_modules") || nombre == ".svn" || nombre == ".git" {
                inf.errores.push(format!("{rel} no debe estar en el paquete"));
            }
        } else {
            if es_prohibido(&nombre) {
                inf.errores.push(format!("{rel} es un archivo sensible o ajeno a la distribución"));
            }
            actuales.insert(rel);
        }
    }
    if actuales.is_empty() {
        inf.errores.push("La carpeta está vacía".into());
    }

    match zip_anterior.and_then(nombres_zip) {
        Some(antes) => {
            // Blazor agrega un hash al nombre (Foo.4fmh910m8j.wasm) que cambia en cada compilación: no es un cambio real
            let sin_hash = |s: &BTreeSet<String>| -> BTreeSet<String> { s.iter().map(|n| re_hash().replace_all(n, ".#.").into_owned()).collect() };
            let (antes, actuales) = (sin_hash(&antes), sin_hash(&actuales));
            let nuevos: Vec<String> = actuales.difference(&antes).cloned().collect();
            let faltan: Vec<String> = antes.difference(&actuales).cloned().collect();
            if !faltan.is_empty() {
                inf.advertencias.push(format!("Archivos del ZIP anterior que ya no están ({}): {}", faltan.len(), resumir(&faltan)));
            }
            if !nuevos.is_empty() {
                inf.advertencias.push(format!("Archivos nuevos respecto del ZIP anterior ({}): {}", nuevos.len(), resumir(&nuevos)));
            }
        }
        None => inf.advertencias.push("No se comparó el contenido con el ZIP anterior".into()),
    }
    inf
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pe(v: Version) -> Vec<u8> {
        let mut b = vec![0u8; 16];
        b.extend_from_slice(&0xFEEF04BDu32.to_le_bytes());
        b.extend_from_slice(&0x0001_0000u32.to_le_bytes());
        b.extend_from_slice(&((v.minor << 16) | v.build).to_le_bytes());
        b.extend_from_slice(&((v.revision << 16) | 0).to_le_bytes());
        b
    }

    fn paquete(dir: &Path, v: Version) {
        for r in REQUERIDOS {
            let p = dir.join(r);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, if r == "MantisWeb.dll" { pe(v) } else { b"x".to_vec() }).unwrap();
        }
        fs::create_dir_all(dir.join("playwright-browsers")).unwrap();
        fs::write(dir.join("playwright-browsers/chrome.exe"), b"x").unwrap();
    }

    #[test]
    fn los_hashes_de_blazor_no_son_cambios() {
        use std::io::Write;
        let t = tempfile::tempdir().unwrap();
        let v = Version::nueva(59, 2052, 2);
        let carpeta = t.path().join("c");
        paquete(&carpeta, v);
        fs::create_dir_all(carpeta.join("wwwroot/_framework")).unwrap();
        fs::write(carpeta.join("wwwroot/_framework/App.jz3hpuo617.wasm"), b"x").unwrap();
        let zip = t.path().join("ant.zip");
        let mut zw = zip::ZipWriter::new(File::create(&zip).unwrap());
        let mut nombres: Vec<String> = REQUERIDOS.iter().map(|s| s.to_string()).collect();
        nombres.push("playwright-browsers/chrome.exe".into());
        nombres.push("wwwroot/_framework/App.m1f09p6aqs.wasm".into());
        for n in nombres {
            zw.start_file(n, zip::write::SimpleFileOptions::default()).unwrap();
            zw.write_all(b"x").unwrap();
        }
        zw.finish().unwrap();
        let inf = validar_paquete(&carpeta, v, Some(&zip));
        assert!(inf.ok() && inf.advertencias.is_empty(), "{:?}", inf.advertencias);
    }

    #[test]
    fn paquete_correcto_y_prohibidos() {
        let t = tempfile::tempdir().unwrap();
        let v = Version::nueva(59, 2052, 2);
        paquete(t.path(), v);
        assert!(validar_paquete(t.path(), v, None).ok());
        assert!(!validar_paquete(t.path(), Version::nueva(59, 2052, 3), None).ok());
        fs::write(t.path().join("appsettings.json"), b"{}").unwrap();
        fs::create_dir_all(t.path().join("VueClientApp/node_modules")).unwrap();
        let inf = validar_paquete(t.path(), v, None);
        assert_eq!(inf.errores.len(), 2, "{:?}", inf.errores);
        assert!(es_prohibido("PRIE_0001.pfx") && !es_prohibido("appsettings.Development.json"));
    }
}
