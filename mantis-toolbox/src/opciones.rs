//! Parámetros de línea de comandos de la parte de bases (y la ayuda general).

use std::env;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};

use crate::config;
use crate::sql::{self, Conexion};

/// Qué bases actualiza el menú "Actualizar". `None` = se elige de la lista.
#[derive(Clone)]
pub enum Alcance {
    /// Todas las bases del servidor
    Todas,
    /// Todas las bases de un cliente (número de 4 dígitos)
    Cliente(Option<String>),
    /// Una sola base (nombre completo)
    Base(Option<String>),
}

pub struct Opciones {
    pub cliente: Option<String>,
    pub contagro: Option<u16>,
    pub sin_confirmar: bool,
    pub sin_actualizar: bool,
    /// Si es Some, se actualizan bases del servidor en lugar de restaurar desde Dropbox.
    pub actualizar: Option<Alcance>,
    /// Restaurar una base desde la carpeta de backups locales (o desde `archivo`).
    pub restaurar_local: bool,
    pub archivo: Option<PathBuf>,
    /// Carpeta de backups locales configurada (None = sin configurar).
    pub backups_locales: Option<PathBuf>,
    /// Al restaurar desde la carpeta local: preguntar o actualizar automáticamente.
    pub actualizar_local: config::ActualizarAlRestaurar,
    pub abrir_config: bool,
    /// Solo lista las bases del servidor con su versión (no modifica nada).
    pub listar: bool,
    /// Borra los backups ya descomprimidos de `destino` cuyo ZIP se conserva.
    pub limpiar: bool,
    pub scripts: PathBuf,
    pub servidor: Conexion,
    pub dropbox: PathBuf,
    pub destino: PathBuf,
    /// Si se leyó MantisToolbox.toml (para mostrarlo al inicio).
    pub config_existe: bool,
    /// Error al armar la conexión desde la configuración (se informa recién al conectar,
    /// así se puede entrar igual al menú Configuración a corregirlo).
    pub error_conexion: Option<anyhow::Error>,
}

/// Valores: parámetros > variables de entorno > MantisToolbox.toml > por defecto.
pub fn leer_opciones() -> Result<Opciones> {
    let (mut cfg, config_existe) = config::Config::cargar()?;

    if let Ok(v) = env::var("MANTIS_SCRIPTS") { cfg.scripts = v; }
    if let Ok(v) = env::var("MANTIS_SQL_SERVER") { cfg.sql.servidor = v; }
    if let Ok(v) = env::var("MANTIS_DROPBOX") { cfg.dropbox = v; }
    if let Ok(v) = env::var("MANTIS_BASES_CLIENTES") { cfg.destino = v; }
    if let Ok(v) = env::var("MANTIS_BACKUPS_LOCALES") { cfg.backups_locales = v; }
    let mut restaurar_local = false;
    let mut archivo: Option<PathBuf> = None;

    let mut cliente = None;
    let mut contagro = None;
    let mut sin_confirmar = false;
    let mut sin_actualizar = false;
    let mut actualizar: Option<Alcance> = None;
    let mut abrir_config = false;
    let mut listar = false;
    let mut limpiar = false;
    let fijar = |a: Alcance, actual: &mut Option<Alcance>| -> Result<()> {
        if actual.is_some() {
            bail!("Usá solo una de --todas, --actualizar-cliente o --base");
        }
        *actual = Some(a);
        Ok(())
    };

    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        let mut valor = || args.next().with_context(|| format!("Falta el valor de {a}"));
        match a.as_str() {
            "--cliente" | "-c" => cliente = Some(valor()?),
            "--servidor" | "-s" => cfg.sql.servidor = valor()?,
            "--dropbox" | "-d" => cfg.dropbox = valor()?,
            "--destino" => cfg.destino = valor()?,
            "--contagro" => contagro = Some(valor()?.trim().parse().context("--contagro debe ser un número")?),
            "--si" | "-y" => sin_confirmar = true,
            "--sin-actualizar" => sin_actualizar = true,
            "--todas" => fijar(Alcance::Todas, &mut actualizar)?,
            "--actualizar-cliente" => {
                let n = normalizar_cliente(&valor()?)?;
                fijar(Alcance::Cliente(Some(n)), &mut actualizar)?
            }
            "--base" | "-b" => fijar(Alcance::Base(Some(valor()?)), &mut actualizar)?,
            "--restaurar-local" => restaurar_local = true,
            "--archivo" => {
                archivo = Some(PathBuf::from(valor()?));
                restaurar_local = true;
            }
            "--carpeta-local" => cfg.backups_locales = valor()?,
            "--config" => abrir_config = true,
            "--listar" => listar = true,
            "--limpiar" => limpiar = true,
            "--scripts" => cfg.scripts = valor()?,
            otro => bail!("Opción desconocida: {otro} (usá --help)"),
        }
    }
    if actualizar.is_some() && (cliente.is_some() || sin_actualizar || restaurar_local) {
        bail!("--todas / --actualizar-cliente / --base no se combinan con --cliente, --restaurar-local / --archivo ni --sin-actualizar");
    }
    if listar && (actualizar.is_some() || cliente.is_some() || restaurar_local) {
        bail!("--listar no se combina con otras acciones");
    }
    if limpiar && (listar || actualizar.is_some() || cliente.is_some() || restaurar_local) {
        bail!("--limpiar no se combina con otras acciones");
    }
    if restaurar_local && cliente.is_some() {
        bail!("--restaurar-local / --archivo no se combinan con --cliente (restaurar desde Dropbox)");
    }
    let backups_locales = (!cfg.backups_locales.trim().is_empty()).then(|| PathBuf::from(cfg.backups_locales.trim()));
    let (servidor, error_conexion) = match cfg.conexion() {
        Ok(c) => (c, None),
        Err(e) => (
            Conexion { servidor: cfg.sql.servidor.clone(), auth: sql::Autenticacion::Windows },
            Some(e),
        ),
    };
    Ok(Opciones {
        error_conexion,
        cliente,
        contagro,
        sin_confirmar,
        sin_actualizar,
        actualizar,
        restaurar_local,
        archivo,
        backups_locales,
        actualizar_local: cfg.actualizar_al_restaurar_local,
        abrir_config,
        listar,
        limpiar,
        scripts: PathBuf::from(&cfg.scripts),
        servidor,
        dropbox: PathBuf::from(&cfg.dropbox),
        destino: PathBuf::from(&cfg.destino),
        config_existe,
    })
}

pub fn normalizar_cliente(s: &str) -> Result<String> {
    let s = s.trim();
    if s.is_empty() || s.len() > 4 || !s.chars().all(|c| c.is_ascii_digit()) {
        bail!("El número de cliente debe tener entre 1 y 4 dígitos (ej: 47 o 0047)");
    }
    let n: u16 = s.parse()?;
    if n == 0 {
        bail!("El número de cliente no puede ser 0");
    }
    Ok(format!("{n:04}"))
}

/// Ayuda de `--help`: tiene que alcanzar para que una IA o un script usen el programa sin conocerlo.
pub const AYUDA: &str = r"Mantis Toolbox: restaura y actualiza bases SQL de clientes Mantis y arma las versiones Win y Web.

Uso sin interacción (scripts, IA): redirigir la entrada (< NUL en cmd; en PowerShell: $null | .\MantisToolbox.exe ...).
Así no pregunta nada: si falta un dato o la confirmación (--si), dice qué falta y sale con código 2.
Sin parámetros abre un menú interactivo.

PRIMERO MIRAR (no modifican nada):
  MantisToolbox --listar                          bases del servidor SQL y su versión
  MantisToolbox win --sugerir                     versión Win propuesta y estado detectado
  MantisToolbox win --completo --dry-run          qué haría el armado Win
  MantisToolbox web --completo --dry-run          qué haría el armado Web

BASES (modifican el servidor SQL; hace falta --si):
  --cliente N[,N...] [--contagro N]               restaura el último backup de esos clientes desde Dropbox (0 = sin ContAgro)
  --archivo RUTA                                  restaura ese backup (Comun/ContAgro según el nombre)
  --restaurar-local [--carpeta-local RUTA]        restaura las bases que se marquen de la carpeta local
  --todas                                         actualiza todas las bases del servidor
  --actualizar-cliente N                          actualiza las bases del cliente N
  --base NOMBRE                                   actualiza una sola base
  --limpiar [--destino RUTA]                      no usa SQL: borra los backups ya descomprimidos cuyo ZIP sigue al lado (sin --si solo los lista)
  Opciones: --si (-y)  --sin-actualizar  --scripts RUTA  --servidor EQUIPO\INSTANCIA[,PUERTO]
            --dropbox RUTA  --destino RUTA

VERSIONES (ver todas las opciones con `win --help` y `web --help`):
  MantisToolbox win --sql --version 59.2055.1 --si     solo genera los acumulativos SQL (no compila ni usa SQL Server)
  MantisToolbox win --completo --version 59.2055.1 --si
  MantisToolbox web --completo --version 59.2055.1 --si
  La versión es Comun.ContAgro.Revisión. Dropbox y SVN solo se tocan con --dropbox / --svn.

CONFIGURACIÓN: MantisToolbox.toml junto al exe (--config, interactivo). Variables: MANTIS_SQL_SERVER,
MANTIS_SCRIPTS, MANTIS_DROPBOX, MANTIS_BASES_CLIENTES, MANTIS_BACKUPS_LOCALES.

CÓDIGOS DE SALIDA: 0 correcto · 1 error · 2 falta un dato o la confirmación (win/web: 3 = validación bloqueante).

PARA UNA IA: mirar antes de modificar, y pedir confirmación al usuario antes de usar --si, --dropbox, --svn o --reemplazar.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normaliza_el_numero_de_cliente() {
        for s in ["47", "0047", " 47 "] {
            assert_eq!(normalizar_cliente(s).unwrap(), "0047");
        }
        for s in ["", "0", "12345", "4a", "-1"] {
            assert!(normalizar_cliente(s).is_err(), "{s}");
        }
    }
}
