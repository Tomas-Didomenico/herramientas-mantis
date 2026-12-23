//! Validación del paquete antes de generar el ZIP. Errores = bloquean; advertencias = se informan.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::actualizar::TipoScript;
use crate::winforms::acumulativo;
use crate::winforms::compilacion::BINARIOS;
use crate::winforms::empaquetado::{self, Comparacion};
use crate::winforms::version::{file_version_de_pe, version_de_nombre_zip, Version};

pub const SQL_CONTAGRO_DLL: &str = "Actualizacion.dll";
pub const SQL_COMUN_DLL: &str = "ActualizacionComun.dll";

#[derive(Debug, Default)]
pub struct Informe {
    pub errores: Vec<String>,
    pub advertencias: Vec<String>,
    pub comparacion: Option<Comparacion>,
}

impl Informe {
    pub fn ok(&self) -> bool {
        self.errores.is_empty()
    }
}

/// Nombres que nunca deben viajar en el paquete (configuración local con credenciales, backups, logs, datos).
fn es_sensible(nombre: &str) -> bool {
    let n = nombre.to_ascii_lowercase();
    n.ends_with(".config") && !n.ends_with(".dll.config") // Mantis.exe.config / app.config: servidor y credenciales locales
        || [".bak", ".bck", ".log", ".mdf", ".ldf", ".sql", ".pfx", ".snk", ".suo", ".user"].iter().any(|e| n.ends_with(e))
}

/// Coherencia entre la versión y los SQL respecto del ZIP base:
/// - mismo Minor (o Build) que el ZIP base → `ActualizacionComun.dll` (o `Actualizacion.dll`) NO debe cambiar
///   (es una sub-versión: solo sube la Revision);
/// - Minor (o Build) mayor → el SQL correspondiente SÍ debe haber cambiado.
pub fn coherencia_sql(base: Version, version: Version, anterior: &BTreeMap<String, String>, nuevo: &BTreeMap<String, String>) -> Vec<String> {
    let mut errores = Vec::new();
    for (dll, nombre, mismo, mayor) in [
        (SQL_CONTAGRO_DLL, "ContAgro", base.build == version.build, version.build > base.build),
        (SQL_COMUN_DLL, "Comun", base.minor == version.minor, version.minor > base.minor),
    ] {
        let cambio = nuevo.get(dll) != anterior.get(dll);
        if mismo && cambio {
            errores.push(format!("{dll} cambió pero la versión {version} mantiene el {} de {base}: debería ser igual al del ZIP base (sub-versión)", if dll == SQL_COMUN_DLL { "Minor" } else { "Build" }));
        }
        if mayor && !cambio {
            errores.push(format!("La versión {version} sube el acumulativo {nombre} respecto de {base} pero {dll} es idéntico al del ZIP base"));
        }
    }
    errores
}

/// Valida `carpeta` (el contenido que se va a comprimir) contra la versión elegida y los SQL de origen.
/// `zip_anterior` permite listar nuevos/modificados/conservados/eliminados.
pub fn validar_paquete(carpeta: &Path, version: Version, databases: &Path, zip_anterior: Option<&Path>) -> Informe {
    let mut inf = Informe::default();

    // 1. Todos los archivos requeridos
    for n in BINARIOS.iter().copied().chain([SQL_CONTAGRO_DLL, SQL_COMUN_DLL]) {
        if !carpeta.join(n).is_file() {
            inf.errores.push(format!("Falta el archivo requerido {n}"));
        }
    }

    // 2. Versión del ejecutable
    match fs::read(carpeta.join("Mantis.exe")) {
        Ok(b) => match file_version_de_pe(&b) {
            Some(v) if v == version => {}
            Some(v) => inf.errores.push(format!("Mantis.exe tiene versión {v} y se eligió {version}")),
            None => inf.errores.push("No se pudo leer la versión de Mantis.exe".into()),
        },
        Err(_) => {} // ya informado como faltante
    }

    // 3. SQL incorporados: bytes idénticos al acumulado de origen, integridad y correspondencia con la versión
    for (t, dll, numero) in [
        (TipoScript::Comun, SQL_COMUN_DLL, version.minor),
        (TipoScript::ContAgro, SQL_CONTAGRO_DLL, version.build),
    ] {
        let Ok(incorporado) = fs::read(carpeta.join(dll)) else { continue };
        let nombre = acumulativo::nombre_tipo(t);
        match fs::read(acumulativo::ruta_acumulado(databases, t, numero)) {
            Ok(origen) if origen == incorporado => {}
            Ok(_) => inf.errores.push(format!(
                "{dll} no coincide byte a byte con {} (hash incorporado {})",
                acumulativo::ruta_acumulado(databases, t, numero).display(),
                &empaquetado::sha256_bytes(&incorporado)[..12]
            )),
            Err(_) => inf.errores.push(format!("No existe el acumulado {nombre} {numero:04} de origen para comparar {dll}")),
        }
        let (e, a) = acumulativo::validar(&incorporado, t, numero);
        inf.errores.extend(e);
        inf.advertencias.extend(a);
    }

    // 4. Archivos sensibles o ajenos
    let hashes = empaquetado::hashes_carpeta(carpeta).unwrap_or_default();
    if let Ok(rd) = fs::read_dir(carpeta) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                inf.errores.push(format!("Hay una carpeta dentro del paquete ({}): debe ser plano", e.file_name().to_string_lossy()));
            }
        }
    }
    let anterior: BTreeMap<String, String> = zip_anterior.and_then(|z| empaquetado::hashes_zip(z).ok()).unwrap_or_default();
    if let Some(base) = zip_anterior.and_then(|z| z.file_name()).and_then(|n| version_de_nombre_zip(&n.to_string_lossy())) {
        inf.errores.extend(coherencia_sql(base, version, &anterior, &hashes));
    }
    for n in hashes.keys() {
        if es_sensible(n) && !(n == SQL_COMUN_DLL || n == SQL_CONTAGRO_DLL) && !anterior.contains_key(n) {
            inf.errores.push(format!("{n} es un archivo sensible o ajeno a la distribución"));
        }
    }

    // 5. Comparación con el ZIP anterior
    if zip_anterior.is_some() {
        let c = empaquetado::comparar(&anterior, &hashes);
        if !c.eliminados.is_empty() {
            inf.advertencias.push(format!("Archivos del ZIP anterior que ya no están: {}", c.eliminados.join(", ")));
        }
        if !c.nuevos.is_empty() {
            inf.advertencias.push(format!("Archivos nuevos respecto del ZIP anterior: {}", c.nuevos.join(", ")));
        }
        let inesperados: Vec<&String> = c.modificados.iter().filter(|m| !BINARIOS.contains(&m.as_str()) && *m != SQL_CONTAGRO_DLL && *m != SQL_COMUN_DLL).collect();
        if !inesperados.is_empty() {
            inf.advertencias.push(format!("Archivos modificados que no son binarios ni SQL de la versión: {inesperados:?}"));
        }
        if c.modificados.is_empty() && c.nuevos.is_empty() && c.eliminados.is_empty() {
            inf.errores.push("El paquete es idéntico al ZIP anterior: no se incorporó ningún cambio".into());
        }
        inf.comparacion = Some(c);
    } else {
        inf.advertencias.push("No hay ZIP anterior para comparar el contenido".into());
    }
    inf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detecta_archivos_sensibles() {
        assert!(es_sensible("Mantis.exe.config"));
        assert!(es_sensible("Cliente_0170.bak"));
        assert!(!es_sensible("MantisAFIP.dll.config"));
        assert!(!es_sensible("Mantis.exe"));
    }

    fn mapa(c: &str, k: &str) -> BTreeMap<String, String> {
        BTreeMap::from([(SQL_CONTAGRO_DLL.to_string(), c.to_string()), (SQL_COMUN_DLL.to_string(), k.to_string())])
    }

    #[test]
    fn sub_version_exige_sql_iguales_y_las_subidas_exigen_cambio() {
        let base = Version::nueva(59, 2053, 1);
        // Sub-versión (solo Revision): ambos SQL sin cambios → correcto; si cambia alguno → error
        assert!(coherencia_sql(base, Version::nueva(59, 2053, 2), &mapa("a", "k"), &mapa("a", "k")).is_empty());
        assert_eq!(coherencia_sql(base, Version::nueva(59, 2053, 2), &mapa("a", "k"), &mapa("B", "k")).len(), 1);
        // Sube el Build: ContAgro debe cambiar; Comun (mismo Minor) no
        assert!(coherencia_sql(base, Version::nueva(59, 2054, 1), &mapa("a", "k"), &mapa("B", "k")).is_empty());
        assert_eq!(coherencia_sql(base, Version::nueva(59, 2054, 1), &mapa("a", "k"), &mapa("a", "k")).len(), 1);
        // Sube el Minor (Comun cambia)
        assert!(coherencia_sql(base, Version::nueva(60, 2053, 1), &mapa("a", "k"), &mapa("a", "K")).is_empty());
        assert_eq!(coherencia_sql(base, Version::nueva(60, 2053, 1), &mapa("a", "k"), &mapa("a", "k")).len(), 1);
    }

    #[test]
    fn carpeta_vacia_informa_faltantes() {
        let t = tempfile::tempdir().unwrap();
        let inf = validar_paquete(t.path(), Version::nueva(59, 2053, 1), t.path(), None);
        assert!(!inf.ok());
        assert!(inf.errores.iter().any(|e| e.contains("Mantis.exe")));
        assert!(inf.errores.len() >= BINARIOS.len() + 2);
    }
}
