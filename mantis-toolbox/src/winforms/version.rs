//! Versión de Mantis Win: `Major.Minor.Build.Revision` (ej. 2.59.2053.1) y su ZIP `Version 59.2053.1.zip`.
//!
//! - Minor = versión de la base Comun (`ActualizacionComun_NNNN`); `frmLogin.cs` la compara con `GEN_VERSIONCOMUN`.
//! - Build = versión de ContAgro (`Actualizacion_NNNN`).
//! - Revision = número de armado de esa versión.
//!
//! El único archivo fuente que guarda la versión es `Mantis/Properties/AssemblyInfo.cs` (líneas
//! `AssemblyVersion` y `AssemblyFileVersion`); el resto de los ensamblados queda en 1.0.0.0.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use regex::bytes::Regex as RegexBytes;
use regex::Regex;

pub const MAJOR: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
    pub revision: u32,
}

impl Version {
    pub fn nueva(minor: u32, build: u32, revision: u32) -> Version {
        Version { major: MAJOR, minor, build, revision }
    }

    /// Acepta "2.59.2053.1" (ejecutable) o "59.2053.1" (nombre del ZIP, con Major = 2).
    pub fn parsear(texto: &str) -> Result<Version> {
        let partes: Vec<&str> = texto.trim().split('.').collect();
        let n = |s: &str| s.trim().parse::<u32>().with_context(|| format!("'{s}' no es un número de versión"));
        match partes.as_slice() {
            [a, b, c, d] => Ok(Version { major: n(a)?, minor: n(b)?, build: n(c)?, revision: n(d)? }),
            [b, c, d] => Ok(Version::nueva(n(b)?, n(c)?, n(d)?)),
            _ => bail!("Versión inválida '{texto}': usá Comun.ContAgro.Revisión (ej. 59.2053.1)"),
        }
    }

    /// "Version 59.2053.1.zip"
    pub fn nombre_zip(&self) -> String {
        format!("Version {}.{}.{}.zip", self.minor, self.build, self.revision)
    }

    /// "Version 59.2053.1" (carpeta de trabajo)
    pub fn nombre_carpeta(&self) -> String {
        format!("Version {}.{}.{}", self.minor, self.build, self.revision)
    }
}

/// Se muestra sin el primer número (nunca cambia): `Minor.Build.Revision`, igual que el nombre del ZIP.
impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.minor, self.build, self.revision)
    }
}

impl Version {
    /// Los cuatro números, como van en AssemblyInfo.cs.
    pub fn completa(&self) -> String {
        format!("{}.{}.{}.{}", self.major, self.minor, self.build, self.revision)
    }
}

/// Interpreta exactamente `Version M.B.R.zip`. Los ZIP de prueba con descripción entre paréntesis
/// (`Version 44.1633.3 (prueba Cande).zip`) no son versiones publicadas y se ignoran.
pub fn version_de_nombre_zip(nombre: &str) -> Option<Version> {
    let re = Regex::new(r"^(?i)Version (\d+)\.(\d+)\.(\d+)\.zip$").unwrap();
    let c = re.captures(nombre)?;
    Some(Version::nueva(c[1].parse().ok()?, c[2].parse().ok()?, c[3].parse().ok()?))
}

/// Todos los ZIP de versión de la carpeta, ordenados numéricamente (de menor a mayor).
pub fn listar_zips(carpeta: &Path) -> Result<Vec<(Version, PathBuf)>> {
    let mut v = Vec::new();
    let entradas = fs::read_dir(carpeta).with_context(|| format!("No se pudo leer la carpeta {}", carpeta.display()))?;
    for e in entradas.flatten() {
        if !e.path().is_file() {
            continue;
        }
        if let Some(ver) = version_de_nombre_zip(&e.file_name().to_string_lossy()) {
            v.push((ver, e.path()));
        }
    }
    v.sort();
    Ok(v)
}

fn regex_atributo(nombre: &str) -> RegexBytes {
    // Solo líneas no comentadas: `[assembly: AssemblyVersion("...")]`
    RegexBytes::new(&format!(r#"(?m)^([ \t]*\[assembly:[ \t]*{nombre}\(")([^"]*)("\)\])"#)).unwrap()
}

/// Lee `AssemblyVersion` y `AssemblyFileVersion` (deben coincidir).
pub fn leer_assembly(contenido: &[u8]) -> Result<Version> {
    let leer = |nombre: &str| -> Result<Version> {
        let re = regex_atributo(nombre);
        let mut it = re.captures_iter(contenido);
        let c = it.next().ok_or_else(|| anyhow!("No se encontró {nombre} en AssemblyInfo.cs"))?;
        if it.next().is_some() {
            bail!("{nombre} aparece más de una vez en AssemblyInfo.cs");
        }
        Version::parsear(std::str::from_utf8(&c[2])?)
    };
    let v = leer("AssemblyVersion")?;
    let f = leer("AssemblyFileVersion")?;
    if v != f {
        bail!("AssemblyVersion ({v}) y AssemblyFileVersion ({f}) no coinciden en AssemblyInfo.cs");
    }
    Ok(v)
}

/// Devuelve el contenido con ambas versiones cambiadas. No toca nada más (BOM, saltos de línea, comentarios).
pub fn aplicar_assembly(contenido: &[u8], nueva: Version) -> Result<Vec<u8>> {
    leer_assembly(contenido)?; // valida que existan una sola vez cada una
    let texto = nueva.completa();
    let mut salida = contenido.to_vec();
    for nombre in ["AssemblyVersion", "AssemblyFileVersion"] {
        let re = regex_atributo(nombre);
        salida = re
            .replace(&salida, |c: &regex::bytes::Captures| {
                let mut r = c[1].to_vec();
                r.extend_from_slice(texto.as_bytes());
                r.extend_from_slice(&c[3]);
                r
            })
            .into_owned();
    }
    Ok(salida)
}

/// FileVersion del ejecutable/DLL (recurso VS_VERSIONINFO), leída buscando la firma 0xFEEF04BD de
/// VS_FIXEDFILEINFO. Sirve para ensamblados .NET; devuelve None si no la encuentra.
pub fn file_version_de_pe(bytes: &[u8]) -> Option<Version> {
    let firma = 0xFEEF04BDu32.to_le_bytes();
    let pos = bytes.windows(4).position(|w| w == firma)?;
    let leer = |o: usize| -> Option<u32> { Some(u32::from_le_bytes(bytes.get(pos + o..pos + o + 4)?.try_into().ok()?)) };
    let (ms, ls) = (leer(8)?, leer(12)?);
    Some(Version { major: ms >> 16, minor: ms & 0xFFFF, build: ls >> 16, revision: ls & 0xFFFF })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASSEMBLY: &str = "// [assembly: AssemblyVersion(\"1.0.*\")]\r\n[assembly: AssemblyVersion(\"2.59.2051.1\")]\r\n[assembly: AssemblyFileVersion(\"2.59.2051.1\")]\r\n";

    #[test]
    fn parsea_y_ordena_numericamente() {
        assert_eq!(Version::parsear("2.59.2053.1").unwrap(), Version::nueva(59, 2053, 1));
        assert_eq!(Version::parsear("59.2053.1").unwrap().completa(), "2.59.2053.1");
        assert!(Version::parsear("59.2053").is_err());
        assert!(Version::nueva(59, 999, 1) < Version::nueva(59, 2053, 1)); // no alfabético
        assert!(Version::nueva(59, 2053, 2) < Version::nueva(59, 2053, 10));
        assert_eq!(Version::nueva(59, 2053, 1).nombre_zip(), "Version 59.2053.1.zip");
    }

    #[test]
    fn nombre_de_zip() {
        assert_eq!(version_de_nombre_zip("Version 59.2052.1.zip"), Some(Version::nueva(59, 2052, 1)));
        assert_eq!(version_de_nombre_zip("Version 44.1633.3 (version de prueba Cande).zip"), None);
        assert_eq!(version_de_nombre_zip("MantisWeb 59.2052.1.zip"), None);
    }

    #[test]
    fn assembly_info_ida_y_vuelta_sin_tocar_el_resto() {
        let v = leer_assembly(ASSEMBLY.as_bytes()).unwrap();
        assert_eq!(v, Version::nueva(59, 2051, 1));
        let nuevo = aplicar_assembly(ASSEMBLY.as_bytes(), Version::nueva(59, 2053, 1)).unwrap();
        let texto = String::from_utf8(nuevo.clone()).unwrap();
        assert_eq!(texto, ASSEMBLY.replace("2.59.2051.1", "2.59.2053.1"));
        assert!(texto.contains("// [assembly: AssemblyVersion(\"1.0.*\")]")); // la línea comentada no se toca
        assert_eq!(leer_assembly(&nuevo).unwrap(), Version::nueva(59, 2053, 1));
    }

    #[test]
    fn assembly_info_inconsistente_falla() {
        let malo = ASSEMBLY.replace("AssemblyFileVersion(\"2.59.2051.1\")", "AssemblyFileVersion(\"2.59.2050.1\")");
        assert!(leer_assembly(malo.as_bytes()).is_err());
    }

    /// Lee la versión real de Mantis.exe dentro del último ZIP publicado. Se omite si no está en este equipo.
    #[test]
    fn file_version_del_exe_real() {
        use std::io::Read;
        let carpeta = PathBuf::from(crate::config::ConfigWinforms::default().versiones_anteriores);
        let Some((v, ruta)) = listar_zips(&carpeta).ok().and_then(|z| z.last().cloned()) else { return };
        let mut zip = zip::ZipArchive::new(std::fs::File::open(ruta).unwrap()).unwrap();
        // El ZIP puede traer todo dentro de una carpeta
        let nombre = zip.file_names().find(|n| n.rsplit(['/', '\\']).next() == Some("Mantis.exe")).unwrap().to_owned();
        let mut exe = Vec::new();
        zip.by_name(&nombre).unwrap().read_to_end(&mut exe).unwrap();
        assert_eq!(file_version_de_pe(&exe), Some(v));
    }
}
