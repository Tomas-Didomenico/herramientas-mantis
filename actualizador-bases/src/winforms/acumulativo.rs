//! Generación de los acumulativos `Actualizacion.sql` (ContAgro) y `ActualizacionComun.sql` (Comun).
//!
//! Regla verificada contra el historial real de `MantisNet.Databases` (ver pruebas):
//!
//! ```text
//! acumulado(N) = acumulado(anterior) SIN su cierre `exec sp_UpdateStatistics`
//!              + "\r\n\r\n" + delta(N)           (una vez por cada delta pendiente, en orden)
//!              + "\r\n\r\n" + `exec sp_UpdateStatistics`   (solo ContAgro)
//! ```
//!
//! El delta se normaliza como lo hace el editor al pegarlo: sin BOM, texto UTF-8 (si el delta está en
//! ANSI/Windows-1252 se convierte) y saltos de línea CRLF. El acumulado anterior se conserva byte a
//! byte (incluido su BOM), salvo los blancos finales. Los acumulados históricos tienen cantidades
//! variables de líneas en blanco entre piezas (edición manual); acá se usa siempre una línea en blanco.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use regex::bytes::Regex;

use crate::actualizar::TipoScript;

pub const CIERRE_ESTADISTICAS: &[u8] = b"exec sp_UpdateStatistics";
const SEPARADOR: &[u8] = b"\r\n\r\n";
const BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

pub fn nombre_tipo(t: TipoScript) -> &'static str {
    match t {
        TipoScript::Comun => "Comun",
        TipoScript::ContAgro => "ContAgro",
    }
}

fn tiene_cierre(t: TipoScript) -> bool {
    t == TipoScript::ContAgro
}

pub fn carpeta(databases: &Path, t: TipoScript, n: u32) -> PathBuf {
    databases.join(format!("{}{:04}", t.prefijo(), n))
}

pub fn ruta_delta(databases: &Path, t: TipoScript, n: u32) -> PathBuf {
    carpeta(databases, t, n).join(format!("{}{:04}.sql", t.prefijo(), n))
}

pub fn ruta_acumulado(databases: &Path, t: TipoScript, n: u32) -> PathBuf {
    carpeta(databases, t, n).join(t.archivo())
}

/// Números de carpeta existentes del tipo (`Actualizacion_NNNN` / `ActualizacionComun_NNNN`), ascendente.
fn numeros(databases: &Path, t: TipoScript) -> Result<Vec<u32>> {
    let mut v = Vec::new();
    let entradas = fs::read_dir(databases)
        .with_context(|| format!("No se pudo leer la carpeta de scripts {}", databases.display()))?;
    for e in entradas.flatten() {
        let nombre = e.file_name().to_string_lossy().into_owned();
        if let Some(n) = nombre.strip_prefix(t.prefijo()).and_then(|s| s.parse::<u32>().ok()) {
            v.push(n);
        }
    }
    v.sort_unstable();
    Ok(v)
}

/// Mayor N que tiene su script incremental (`..._N.sql`). Puede no estar listo para publicar.
pub fn ultimo_delta(databases: &Path, t: TipoScript) -> Result<Option<u32>> {
    Ok(numeros(databases, t)?.into_iter().rev().find(|&n| ruta_delta(databases, t, n).is_file()))
}

/// Mayor N (menor que `antes_de`) que ya tiene acumulado.
pub fn acumulado_previo(databases: &Path, t: TipoScript, antes_de: u32) -> Result<Option<u32>> {
    Ok(numeros(databases, t)?.into_iter().rev().find(|&n| n < antes_de && ruta_acumulado(databases, t, n).is_file()))
}

/// Delta a texto UTF-8 con CRLF y sin BOM. Si no es UTF-8 válido se interpreta como Windows-1252.
fn normalizar_delta(delta: &[u8]) -> Vec<u8> {
    let sin_bom = delta.strip_prefix(BOM).unwrap_or(delta);
    let texto: String = match std::str::from_utf8(sin_bom) {
        Ok(s) => s.to_owned(),
        Err(_) => sin_bom.iter().map(|&b| cp1252(b)).collect(),
    };
    let mut salida = String::with_capacity(texto.len() + texto.len() / 40);
    let mut previo = '\0';
    for c in texto.chars() {
        match c {
            '\n' if previo != '\r' => salida.push_str("\r\n"),
            '\r' => salida.push_str("\r\n"),
            '\n' => {}
            c => salida.push(c),
        }
        previo = c;
    }
    salida.into_bytes()
}

fn cp1252(b: u8) -> char {
    const ALTA: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}', '\u{90}', '‘', '’',
        '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
    ];
    if (0x80..0xA0).contains(&b) { ALTA[(b - 0x80) as usize] } else { b as char }
}

fn recortar_blancos_finales(mut v: Vec<u8>) -> Vec<u8> {
    while matches!(v.last(), Some(b'\r' | b'\n' | b' ' | b'\t')) {
        v.pop();
    }
    v
}

/// Quita `exec sp_UpdateStatistics` del final (sin distinguir mayúsculas). `v` ya viene sin blancos finales.
fn quitar_cierre(v: &[u8]) -> Option<&[u8]> {
    let i = v.len().checked_sub(CIERRE_ESTADISTICAS.len())?;
    v[i..].eq_ignore_ascii_case(CIERRE_ESTADISTICAS).then(|| &v[..i])
}

/// Núcleo puro: arma el acumulado a partir del anterior y los deltas pendientes (en orden).
pub fn construir(anterior: &[u8], deltas: &[&[u8]], t: TipoScript) -> Vec<u8> {
    // Recortar antes de quitar el cierre: un anterior que termina en "exec sp_UpdateStatistics\r\n" lo duplicaría
    let recortado = recortar_blancos_finales(anterior.to_vec());
    let base = quitar_cierre(&recortado).unwrap_or(&recortado);
    let mut salida = recortar_blancos_finales(base.to_vec());
    for d in deltas {
        let d = recortar_blancos_finales(normalizar_delta(d));
        salida.extend_from_slice(SEPARADOR);
        salida.extend_from_slice(&d);
    }
    if tiene_cierre(t) {
        salida.extend_from_slice(SEPARADOR);
        salida.extend_from_slice(CIERRE_ESTADISTICAS);
    }
    salida
}

/// Qué se va a generar: acumulado anterior, deltas pendientes y destino.
#[derive(Debug, Clone)]
#[allow(dead_code)] // `numero`, `destino` y `existe` describen el plan para quien lo muestre
pub struct Plan {
    pub tipo: TipoScript,
    pub numero: u32,
    pub anterior: u32,
    /// Deltas que se agregan, en orden (siempre termina en `numero`).
    pub deltas: Vec<u32>,
    pub destino: PathBuf,
    /// Ya existe un acumulado en `destino`.
    pub existe: bool,
}

pub fn planificar(databases: &Path, t: TipoScript, numero: u32) -> Result<Plan> {
    if !ruta_delta(databases, t, numero).is_file() {
        bail!("No existe el script incremental {}", ruta_delta(databases, t, numero).display());
    }
    let Some(anterior) = acumulado_previo(databases, t, numero)? else {
        bail!("No hay ningún acumulado {} anterior a {numero} en {}", nombre_tipo(t), databases.display());
    };
    // Si entre el último acumulado y N hay otros incrementales sin acumular, se incluyen todos (en orden).
    let deltas: Vec<u32> = numeros(databases, t)?
        .into_iter()
        .filter(|&n| n > anterior && n <= numero && ruta_delta(databases, t, n).is_file())
        .collect();
    let destino = ruta_acumulado(databases, t, numero);
    Ok(Plan { tipo: t, numero, anterior, deltas, existe: destino.is_file(), destino })
}

/// Lee los archivos y arma el contenido. No escribe nada.
pub fn generar(databases: &Path, plan: &Plan) -> Result<Vec<u8>> {
    let t = plan.tipo;
    let previo = fs::read(ruta_acumulado(databases, t, plan.anterior))
        .with_context(|| format!("No se pudo leer el acumulado {}", ruta_acumulado(databases, t, plan.anterior).display()))?;
    let mut contenidos = Vec::new();
    for &n in &plan.deltas {
        let ruta = ruta_delta(databases, t, n);
        let bytes = fs::read(&ruta).with_context(|| format!("No se pudo leer {}", ruta.display()))?;
        // Evita duplicar una migración que el acumulado anterior ya trae
        if procedimiento_creado(&previo, n) {
            bail!("El acumulado anterior ({}) ya contiene AlterTable_{n:04}: no se vuelve a agregar {}", plan.anterior, ruta.display());
        }
        contenidos.push(bytes);
    }
    let refs: Vec<&[u8]> = contenidos.iter().map(|v| v.as_slice()).collect();
    Ok(construir(&previo, &refs, t))
}

/// Escritura atómica (archivo temporal + renombrar).
pub fn escribir(destino: &Path, contenido: &[u8]) -> Result<()> {
    let tmp = destino.with_extension("sql.parcial");
    fs::write(&tmp, contenido).with_context(|| format!("No se pudo escribir {}", tmp.display()))?;
    if destino.exists() {
        fs::remove_file(destino).with_context(|| format!("No se pudo reemplazar {}", destino.display()))?;
    }
    fs::rename(&tmp, destino).with_context(|| format!("No se pudo renombrar {}", tmp.display()))?;
    Ok(())
}

fn re_crear() -> Regex {
    Regex::new(r"(?i)create\s+proc(?:edure)?\s+(?:\[?dbo\]?\.)?\[?AlterTable_(\d+)\]?").unwrap()
}

/// ¿El script ya crea `AlterTable_N`?
pub fn procedimiento_creado(script: &[u8], n: u32) -> bool {
    re_crear().captures_iter(script).any(|c| std::str::from_utf8(&c[1]).ok().and_then(|s| s.parse::<u32>().ok()) == Some(n))
}

/// Última migración que ejecuta el acumulado (`exec AlterTable_N`, última aparición).
pub fn ultima_migracion(script: &[u8]) -> Option<u32> {
    let re = Regex::new(r"(?i)exec(?:ute)?\s+(?:\[?dbo\]?\.)?\[?AlterTable_(\d+)\]?").unwrap();
    re.captures_iter(script).last().and_then(|c| std::str::from_utf8(&c[1]).ok()?.parse().ok())
}

/// Problemas de un acumulado ya armado: (errores bloqueantes, advertencias).
pub fn validar(script: &[u8], t: TipoScript, numero: u32) -> (Vec<String>, Vec<String>) {
    let (mut errores, mut avisos) = (Vec::new(), Vec::new());
    let nombre = nombre_tipo(t);
    let recortado = recortar_blancos_finales(script.to_vec());
    let mut sin_cierre: &[u8] = script;
    if tiene_cierre(t) {
        match quitar_cierre(&recortado) {
            Some(s) => sin_cierre = s,
            None => errores.push(format!("Acumulado {nombre}: no termina con 'exec sp_UpdateStatistics'")),
        }
    }
    match ultima_migracion(sin_cierre) {
        Some(u) if u == numero => {}
        Some(u) => errores.push(format!("Acumulado {nombre}: la última migración es AlterTable_{u:04} y se esperaba AlterTable_{numero:04}")),
        None => errores.push(format!("Acumulado {nombre}: no se encontró ninguna 'exec AlterTable_N'")),
    }
    // Duplicados: la migración nueva debe crearse una sola vez; en el resto solo se avisa.
    let mut cuenta = std::collections::BTreeMap::<u32, u32>::new();
    for c in re_crear().captures_iter(script) {
        if let Some(n) = std::str::from_utf8(&c[1]).ok().and_then(|s| s.parse::<u32>().ok()) {
            *cuenta.entry(n).or_default() += 1;
        }
    }
    match cuenta.get(&numero).copied().unwrap_or(0) {
        1 => {}
        0 => errores.push(format!("Acumulado {nombre}: no crea AlterTable_{numero:04}")),
        k => errores.push(format!("Acumulado {nombre}: AlterTable_{numero:04} está duplicada ({k} veces)")),
    }
    let dup: Vec<u32> = cuenta.iter().filter(|(&n, &k)| k > 1 && n != numero).map(|(&n, _)| n).collect();
    if !dup.is_empty() {
        avisos.push(format!("Acumulado {nombre}: {} migraciones históricas aparecen duplicadas (ej. {:?}); ya venían así", dup.len(), &dup[..dup.len().min(3)]));
    }
    (errores, avisos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(n: u32) -> Vec<u8> {
        format!("if exists (select * from dbo.sysobjects where id = object_id(N'[dbo].[AlterTable_{n}]'))\r\ndrop procedure [dbo].[AlterTable_{n}]\r\nGO\r\n\r\nCREATE PROCEDURE [AlterTable_{n}]\r\nAS\r\nSELECT 'línea {n}'\r\nGO\r\n\r\nexec AlterTable_{n}\r\n").into_bytes()
    }

    fn acumulado_base() -> Vec<u8> {
        let mut v = BOM.to_vec();
        v.extend_from_slice(b"CREATE PROCEDURE sp_UpdateStatistics\r\nGO\r\n\r\n");
        v.extend_from_slice(&delta(2049));
        v.extend_from_slice(b"\r\nexec sp_UpdateStatistics");
        v
    }

    #[test]
    fn contagro_quita_cierre_agrega_delta_y_cierre() {
        let ant = acumulado_base();
        let d = delta(2050);
        let r = construir(&ant, &[&d], TipoScript::ContAgro);
        assert!(r.starts_with(BOM));
        assert!(r.ends_with(b"exec AlterTable_2050\r\n\r\nexec sp_UpdateStatistics"));
        assert_eq!(r.windows(24).filter(|w| *w == CIERRE_ESTADISTICAS).count(), 1, "el cierre viejo se quita y queda uno solo, al final");
        // el anterior (sin cierre ni blancos finales) se conserva intacto
        let base = recortar_blancos_finales(ant[..ant.len() - 24].to_vec());
        assert!(r.starts_with(&base));
    }

    #[test]
    fn cierre_con_salto_final_no_se_duplica() {
        let mut ant = acumulado_base();
        ant.extend_from_slice(b"\r\n\r\n");
        let r = construir(&ant, &[&delta(2050)], TipoScript::ContAgro);
        assert_eq!(r.windows(24).filter(|w| *w == CIERRE_ESTADISTICAS).count(), 1);
        assert!(r.ends_with(b"exec AlterTable_2050\r\n\r\nexec sp_UpdateStatistics"));
    }

    #[test]
    fn cierre_en_mayusculas_o_con_blancos_finales() {
        let mut ant = acumulado_base();
        let n = ant.len();
        ant[n - 24..].make_ascii_uppercase();
        ant.extend_from_slice(b"  \r\n");
        let r = construir(&ant, &[&delta(2050)], TipoScript::ContAgro);
        assert_eq!(r.windows(24).filter(|w| w.eq_ignore_ascii_case(CIERRE_ESTADISTICAS)).count(), 1);
        assert!(validar(&ant, TipoScript::ContAgro, 2049).0.is_empty());
        assert!(procedimiento_creado(b"CREATE PROC [dbo].[AlterTable_0007]", 7));
        assert_eq!(ultima_migracion(b"EXECUTE [dbo].[AlterTable_0007]"), Some(7));
    }

    #[test]
    fn comun_no_agrega_cierre() {
        let r = construir(b"previo\r\nexec AlterTable_0058", &[&delta(59)], TipoScript::Comun);
        assert!(r.ends_with(b"exec AlterTable_59"));
        assert!(!r.windows(24).any(|w| w == CIERRE_ESTADISTICAS));
    }

    #[test]
    fn delta_en_ansi_y_lf_se_normaliza() {
        let d = b"SELECT 'autom\xe1tica'\nGO";
        let r = construir(b"x", &[d], TipoScript::Comun);
        assert_eq!(r, "x\r\n\r\nSELECT 'automática'\r\nGO".as_bytes());
    }

    #[test]
    fn varios_deltas_pendientes_en_orden() {
        let r = construir(b"x", &[&delta(2051), &delta(2052)], TipoScript::ContAgro);
        let a = r.windows(15).position(|w| w == b"AlterTable_2051").unwrap();
        let b = r.windows(15).position(|w| w == b"AlterTable_2052").unwrap();
        assert!(a < b);
    }

    #[test]
    fn es_idempotente_sobre_la_migracion() {
        assert!(procedimiento_creado(&delta(2050), 2050));
        assert!(!procedimiento_creado(&delta(2050), 2051));
        let (e, _) = validar(&construir(&acumulado_base(), &[&delta(2050)], TipoScript::ContAgro), TipoScript::ContAgro, 2050);
        assert!(e.is_empty(), "{e:?}");
        let (e, _) = validar(&construir(&acumulado_base(), &[&delta(2050)], TipoScript::ContAgro), TipoScript::ContAgro, 2051);
        assert!(!e.is_empty());
    }

    /// Reproduce con la regla los acumulativos reales 2050-2052 (byte a byte). Se omite si no existe
    /// la carpeta de scripts de este equipo.
    #[test]
    fn reproduce_acumulativos_reales_contagro_recientes() {
        let dir = Path::new(crate::config::SCRIPTS_POR_DEFECTO);
        if !dir.is_dir() {
            return;
        }
        let mut comparados = 0;
        for n in 2050..=2052u32 {
            let esperado = match fs::read(ruta_acumulado(dir, TipoScript::ContAgro, n)) { Ok(b) => b, Err(_) => continue };
            let plan = planificar(dir, TipoScript::ContAgro, n).unwrap();
            if plan.anterior != n - 1 || procedimiento_creado(&fs::read(ruta_acumulado(dir, TipoScript::ContAgro, n - 1)).unwrap(), n) {
                continue;
            }
            assert_eq!(generar(dir, &plan).unwrap(), esperado, "Actualizacion_{n} no se reproduce byte a byte");
            comparados += 1;
        }
        println!("acumulativos reales reproducidos: {comparados}");
    }

    /// Mide cuántos acumulativos históricos se reproducen exactamente (informativo; no falla).
    #[test]
    fn estadistica_historica() {
        let dir = Path::new(crate::config::SCRIPTS_POR_DEFECTO);
        if !dir.is_dir() {
            return;
        }
        for (t, desde) in [(TipoScript::ContAgro, 1900u32), (TipoScript::Comun, 40)] {
            let (mut exactos, mut total) = (0, 0);
            for n in desde..=ultimo_delta(dir, t).unwrap().unwrap_or(0) {
                let (Ok(esp), Ok(prev), Ok(d)) = (
                    fs::read(ruta_acumulado(dir, t, n)),
                    fs::read(ruta_acumulado(dir, t, n - 1)),
                    fs::read(ruta_delta(dir, t, n)),
                ) else { continue };
                total += 1;
                if construir(&prev, &[&d], t) == esp {
                    exactos += 1;
                }
            }
            println!("{}: {exactos}/{total} exactos desde {desde}", nombre_tipo(t));
        }
    }
}
