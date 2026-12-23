//! Ejecuta el último script acumulado de MantisNet.Databases sobre las bases restauradas
//! y vuelve a crear en la ContAgro las vistas de las tablas de la Comun (como hace Mantis al actualizar).
//!
//! "Último" = el Actualizacion.sql / ActualizacionComun.sql de la carpeta con número más alto
//! que lo contenga (las carpetas más nuevas a veces solo traen el script incremental).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use indicatif::{ProgressBar, ProgressStyle};

use crate::sql::{self, ident, texto, Conexion};

#[derive(Debug, Clone)]
pub struct Script {
    pub ruta: PathBuf,
    pub version: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TipoScript {
    Comun,
    ContAgro,
}

impl TipoScript {
    pub fn prefijo(self) -> &'static str {
        match self {
            TipoScript::Comun => "ActualizacionComun_",
            TipoScript::ContAgro => "Actualizacion_",
        }
    }
    pub fn archivo(self) -> &'static str {
        match self {
            TipoScript::Comun => "ActualizacionComun.sql",
            TipoScript::ContAgro => "Actualizacion.sql",
        }
    }
    fn tabla_version(self) -> &'static str {
        match self {
            TipoScript::Comun => "GEN_VERSIONCOMUN",
            TipoScript::ContAgro => "Gen_Version",
        }
    }
}

/// Busca el script acumulado más nuevo del tipo pedido.
pub fn ultimo_script(carpeta: &Path, tipo: TipoScript) -> Result<Option<Script>> {
    let mut mejor: Option<Script> = None;
    let entradas = fs::read_dir(carpeta)
        .with_context(|| format!("No se pudo leer la carpeta de scripts {}", carpeta.display()))?;
    for e in entradas.flatten() {
        let nombre = e.file_name().to_string_lossy().into_owned();
        let Some(numero) = nombre.strip_prefix(tipo.prefijo()) else { continue };
        let Ok(version) = numero.parse::<u32>() else { continue };
        let ruta = e.path().join(tipo.archivo());
        if ruta.is_file() && mejor.as_ref().map_or(true, |m| version > m.version) {
            mejor = Some(Script { ruta, version });
        }
    }
    Ok(mejor)
}

/// Lee el script: UTF-8 (con o sin BOM); si no es UTF-8 válido, se interpreta como Latin-1/ANSI.
fn leer_script(ruta: &Path) -> Result<String> {
    let bytes = fs::read(ruta).with_context(|| format!("No se pudo leer {}", ruta.display()))?;
    let sin_bom = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    Ok(match std::str::from_utf8(sin_bom) {
        Ok(s) => s.to_owned(),
        Err(_) => sin_bom.iter().map(|&b| b as char).collect(),
    })
}

/// Separa el script en lotes por las líneas "GO" (igual que SSMS / SMO).
fn separar_lotes(script: &str) -> Vec<(usize, String)> {
    let mut lotes = Vec::new();
    let mut actual = String::new();
    let mut linea_inicio = 1;
    for (i, linea) in script.lines().enumerate() {
        if linea.trim().eq_ignore_ascii_case("go") {
            if !actual.trim().is_empty() {
                lotes.push((linea_inicio, std::mem::take(&mut actual)));
            }
            actual.clear();
            linea_inicio = i + 2;
        } else {
            actual.push_str(linea);
            actual.push('\n');
        }
    }
    if !actual.trim().is_empty() {
        lotes.push((linea_inicio, actual));
    }
    lotes
}

/// Versión de una base Mantis (MAX(Version) de Gen_Version / GEN_VERSIONCOMUN).
/// None si la base no tiene la tabla de versión.
pub async fn version_base(c: &mut sql::Sql, base: &str, tipo: TipoScript) -> Option<i64> {
    let q = format!(
        "SELECT CAST(ISNULL(MAX(Version), 0) AS bigint) FROM {}.dbo.{}",
        ident(base),
        tipo.tabla_version()
    );
    let fila = c.simple_query(q).await.ok()?.into_row().await.ok()??;
    fila.try_get::<i64, _>(0).ok().flatten()
}

/// Bases del servidor de un tipo (online y no solo-lectura), ordenadas por nombre.
pub async fn listar_bases(c: &mut sql::Sql, tipo: TipoScript) -> Result<Vec<String>> {
    let patron = match tipo {
        TipoScript::Comun => "Mantis[_]Comun[_]%",
        TipoScript::ContAgro => "Mantis[_]ContAgro[_]%",
    };
    let filas = c
        .query(
            "SELECT name FROM sys.databases WHERE name LIKE @P1 AND state_desc = 'ONLINE' AND is_read_only = 0 ORDER BY name",
            &[&patron],
        )
        .await?
        .into_first_result()
        .await?;
    Ok(filas
        .iter()
        .filter_map(|f| f.get::<&str, _>(0).map(str::to_owned))
        .collect())
}

pub enum ResultadoScript {
    /// La base ya estaba en la versión del script o más nueva: no se ejecutó nada.
    AlDia(i64),
    Actualizada { antes: i64, despues: Option<i64> },
}

/// La base quedó (al menos) en la versión del script.
pub fn version_alcanzada(despues: Option<i64>, script: &Script) -> bool {
    despues.is_some_and(|v| v >= script.version as i64)
}

/// Ejecuta `script` sobre `base` con barra de progreso por lote, salvo que la base ya esté al día.
pub async fn ejecutar_script(
    servidor: &Conexion,
    base: &str,
    script: &Script,
    tipo: TipoScript,
) -> Result<ResultadoScript> {
    let mut c = sql::conectar(servidor).await?;
    let antes = version_base(&mut c, base, tipo).await.with_context(|| {
        format!("No se pudo leer la versión de {base} (tabla {})", tipo.tabla_version())
    })?;
    if antes >= script.version as i64 {
        return Ok(ResultadoScript::AlDia(antes));
    }

    let texto_script = leer_script(&script.ruta)?;
    let lotes = separar_lotes(&texto_script);
    if lotes.is_empty() {
        bail!("El script {} está vacío", script.ruta.display());
    }

    c.simple_query(format!("USE {}", ident(base)))
        .await
        .map_err(sql::explicar_error)?
        .into_results()
        .await?;

    let pb = ProgressBar::new(lotes.len() as u64);
    pb.set_style(
        ProgressStyle::with_template(
            "  {msg:<10} {spinner:.magenta} [{bar:40.magenta/white}] {pos:>5}/{len:<5} lotes  {elapsed_precise}",
        )
        .unwrap()
        .progress_chars("█▓░"),
    );
    pb.set_message("Script");
    pb.enable_steady_tick(Duration::from_millis(100));

    for (n, (linea, lote)) in lotes.iter().enumerate() {
        let r = async { c.simple_query(lote.as_str()).await?.into_results().await }.await;
        if let Err(e) = r {
            pb.abandon_with_message("Error");
            let extracto: String = lote
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(4)
                .map(|l| format!("\n        | {}", l.trim_end()))
                .collect();
            return Err(anyhow!(
                "{}\n      en {} (lote {} de {}, línea {}):{}",
                sql::explicar_error(e),
                script.ruta.display(),
                n + 1,
                lotes.len(),
                linea,
                extracto
            ));
        }
        pb.inc(1);
    }
    pb.finish_with_message("Ejecutado");

    let despues = version_base(&mut c, base, tipo).await;
    Ok(ResultadoScript::Actualizada { antes, despues })
}

/// Crea (o recrea) en la ContAgro una vista por cada tabla de la Comun, igual que
/// Mant_ComunDatabaseService.createVistasComun. No toca nombres que en la ContAgro sean tablas.
pub async fn crear_vistas_comun(servidor: &Conexion, base_comun: &str, base_contagro: &str) -> Result<usize> {
    let mut c = sql::conectar(servidor).await?;
    let comun = ident(base_comun);
    let contagro = ident(base_contagro);
    let lote = format!(
        r#"
SET NOCOUNT ON;
DECLARE @t sysname, @cols nvarchar(max), @sql nvarchar(max), @n int = 0;
DECLARE tablas CURSOR LOCAL FAST_FORWARD FOR
    SELECT t.name FROM {comun}.sys.tables t
    WHERE t.is_ms_shipped = 0 AND t.name NOT LIKE 'sys%' AND t.name <> 'dtproperties'
      AND SCHEMA_NAME(t.schema_id) = 'dbo'
      AND NOT EXISTS (SELECT 1 FROM {contagro}.sys.tables x WHERE x.name = t.name);
OPEN tablas;
FETCH NEXT FROM tablas INTO @t;
WHILE @@FETCH_STATUS = 0
BEGIN
    SELECT @cols = STUFF((
        SELECT N' , ' + QUOTENAME(col.name)
        FROM {comun}.sys.columns col
        JOIN {comun}.sys.tables tt ON tt.object_id = col.object_id
        WHERE tt.name = @t AND SCHEMA_NAME(tt.schema_id) = 'dbo'
        ORDER BY col.column_id
        FOR XML PATH(''), TYPE).value('.', 'nvarchar(max)'), 1, 3, N'');

    SET @sql = N'IF OBJECT_ID(N''dbo.' + REPLACE(QUOTENAME(@t), '''', '''''') + N''', ''V'') IS NOT NULL DROP VIEW dbo.' + QUOTENAME(@t);
    EXEC {contagro}.sys.sp_executesql @sql;
    SET @sql = N'CREATE VIEW dbo.' + QUOTENAME(@t) + N' AS SELECT ' + @cols + N' FROM ' + {nombre_comun} + N'.dbo.' + QUOTENAME(@t);
    EXEC {contagro}.sys.sp_executesql @sql;
    SET @n += 1;
    FETCH NEXT FROM tablas INTO @t;
END
CLOSE tablas; DEALLOCATE tablas;
SELECT @n;
"#,
        nombre_comun = texto(&ident(base_comun)),
    );
    let fila = c
        .simple_query(lote)
        .await
        .map_err(sql::explicar_error)?
        .into_row()
        .await
        .map_err(sql::explicar_error)?;
    Ok(fila.and_then(|f| f.try_get::<i32, _>(0).ok().flatten()).unwrap_or(0) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separa_por_go_y_guarda_la_linea_de_cada_lote() {
        let lotes = separar_lotes("select 1\r\nGO\r\n\r\n  go  \nselect 'GO'\n-- go\nselect 2\nGo\n");
        assert_eq!(lotes, vec![(1, "select 1\n".to_owned()), (5, "select 'GO'\n-- go\nselect 2\n".to_owned())]);
        assert_eq!(separar_lotes("select 1").len(), 1); // sin GO final
        assert!(separar_lotes("GO\n\nGO\n").is_empty());
    }

    #[test]
    fn lee_utf8_con_bom_y_ansi() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a.sql");
        for bytes in [&b"\xEF\xBB\xBFa\xC3\xB1o"[..], b"a\xC3\xB1o", b"a\xF1o"] {
            fs::write(&f, bytes).unwrap();
            assert_eq!(leer_script(&f).unwrap(), "año");
        }
    }

    #[test]
    fn elige_la_carpeta_mas_alta_que_tenga_el_acumulado() {
        let t = tempfile::tempdir().unwrap();
        for (carpeta, archivo) in [
            ("Actualizacion_999", "Actualizacion.sql"),
            ("Actualizacion_2062", "Actualizacion.sql"),
            ("Actualizacion_2063", "Actualizacion_2063.sql"), // solo el incremental
            ("Actualizacion_vieja", "Actualizacion.sql"),
            ("ActualizacionComun_0059", "ActualizacionComun.sql"),
        ] {
            fs::create_dir_all(t.path().join(carpeta)).unwrap();
            fs::write(t.path().join(carpeta).join(archivo), "x").unwrap();
        }
        assert_eq!(ultimo_script(t.path(), TipoScript::ContAgro).unwrap().unwrap().version, 2062);
        assert_eq!(ultimo_script(t.path(), TipoScript::Comun).unwrap().unwrap().version, 59);
        assert!(ultimo_script(&t.path().join("no existe"), TipoScript::Comun).is_err());
    }

    #[test]
    fn detecta_si_la_base_no_llego_a_la_version() {
        let s = Script { ruta: PathBuf::new(), version: 2063 };
        assert!(version_alcanzada(Some(2063), &s) && version_alcanzada(Some(2064), &s));
        assert!(!version_alcanzada(Some(2062), &s) && !version_alcanzada(None, &s));
    }
}
