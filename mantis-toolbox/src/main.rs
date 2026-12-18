//! Mantis Toolbox (antes «Herramientas Mantis - Actualizador de bases»).
//!
//! 1. Lista los clientes con backups en Dropbox y se marcan uno o varios (o --cliente 21,47).
//! 2. Busca en Dropbox el último backup de Mantis_Comun_NNNN y de cada Mantis_ContAgro_NNNN_EEEE.
//! 3. Pregunta qué ContAgro restaurar (Enter = 1).
//! 4. Copia los backups a C:\Bases Clientes\NNNN, los descomprime y los restaura en el SQL local.
//! 5. Ejecuta el último ActualizacionComun.sql / Actualizacion.sql de MantisNet.Databases sobre
//!    las bases restauradas y recrea en la ContAgro las vistas de las tablas de la Comun.
//!
//! Opciones (todas opcionales):
//!   --cliente 47            evita la pregunta del número de cliente
//!   --servidor EQUIPO\INST  instancia de SQL Server (o variable MANTIS_SQL_SERVER)
//!   --dropbox  RUTA         carpeta de Dropbox    (o variable MANTIS_DROPBOX)
//!   --destino  RUTA         carpeta de backups     (o variable MANTIS_BASES_CLIENTES)
//!   --contagro N            evita la pregunta de qué ContAgro restaurar (0 = ninguna)
//!   --si                    no pide confirmación antes de restaurar
//!   --scripts RUTA          carpeta MantisNet.Databases (o variable MANTIS_SCRIPTS)
//!   --sin-actualizar        solo restaura, no ejecuta los scripts de actualización

mod actualizar;
mod archivos;
mod buscar;
mod config;
mod sql;
mod web;
mod winforms;

use std::env;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use chrono::Local;
use console::{style, Term};
use dialoguer::{theme::ColorfulTheme, Confirm, FuzzySelect, Input, MultiSelect, Select};

use archivos::formatear_tamanio;
use buscar::{Backup, TipoBase};
use sql::Conexion;

const DIAS_BACKUP_VIEJO: i64 = 7;

/// Qué bases actualiza el menú "Actualizar". `None` = se elige de la lista.
#[derive(Clone)]
enum Alcance {
    /// Todas las bases del servidor
    Todas,
    /// Todas las bases de un cliente (número de 4 dígitos)
    Cliente(Option<String>),
    /// Una sola base (nombre completo)
    Base(Option<String>),
}

struct Opciones {
    cliente: Option<String>,
    contagro: Option<u16>,
    sin_confirmar: bool,
    sin_actualizar: bool,
    /// Si es Some, se actualizan bases del servidor en lugar de restaurar desde Dropbox.
    actualizar: Option<Alcance>,
    /// Restaurar una base desde la carpeta de backups locales (o desde `archivo`).
    restaurar_local: bool,
    archivo: Option<PathBuf>,
    /// Carpeta de backups locales configurada (None = sin configurar).
    backups_locales: Option<PathBuf>,
    /// Al restaurar desde la carpeta local: preguntar o actualizar automáticamente.
    actualizar_local: config::ActualizarAlRestaurar,
    abrir_config: bool,
    /// Solo lista las bases del servidor con su versión (no modifica nada).
    listar: bool,
    scripts: PathBuf,
    servidor: Conexion,
    dropbox: PathBuf,
    destino: PathBuf,
    /// Si se leyó MantisToolbox.toml (para mostrarlo al inicio).
    config_existe: bool,
    /// Error al armar la conexión desde la configuración (se informa recién al conectar,
    /// así se puede entrar igual al menú Configuración a corregirlo).
    error_conexion: Option<anyhow::Error>,
}

/// Valores: parámetros > variables de entorno > MantisToolbox.toml > por defecto.
fn leer_opciones() -> Result<Opciones> {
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
        scripts: PathBuf::from(&cfg.scripts),
        servidor,
        dropbox: PathBuf::from(&cfg.dropbox),
        destino: PathBuf::from(&cfg.destino),
        config_existe,
    })
}

fn normalizar_cliente(s: &str) -> Result<String> {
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

fn titulo(t: &str) {
    println!();
    println!("{}", style(format!("▌ {t}")).cyan().bold());
}

fn ok(t: impl AsRef<str>) {
    println!("  {} {}", style("✔").green().bold(), t.as_ref());
}

fn aviso(t: impl AsRef<str>) {
    println!("  {} {}", style("⚠").yellow().bold(), style(t.as_ref()).yellow());
}

fn info(t: impl AsRef<str>) {
    println!("  {} {}", style("•").dim(), t.as_ref());
}

/// Falta un dato o una confirmación que sin terminal no se puede pedir: sale con código 2 (como `win` y `web`).
#[derive(Debug)]
struct FaltaDato(String);

impl std::fmt::Display for FaltaDato {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FaltaDato {}

/// El usuario apretó Escape en una lista: se vuelve al menú principal sin hacer nada.
#[derive(Debug)]
struct Volver;

impl std::fmt::Display for Volver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cancelado")
    }
}

impl std::error::Error for Volver {}

/// Resultado de una lista con Escape habilitado: None (Escape) corta y vuelve al menú.
fn o_volver<T>(r: Option<T>) -> Result<T> {
    r.ok_or_else(|| Volver.into())
}

/// Sin terminal (scripts, MCP) no se puede preguntar nada.
fn sin_terminal() -> bool {
    !std::io::stdin().is_terminal()
}

/// Llamar antes de cada pregunta: sin terminal, falla diciendo qué parámetro falta (y sus opciones).
fn sin_preguntar(falta: impl FnOnce() -> String) -> Result<()> {
    if sin_terminal() {
        return Err(FaltaDato(falta()).into());
    }
    Ok(())
}

/// Confirmación antes de modificar (por defecto sí); sin terminal hace falta --si.
fn confirmar(pregunta: &str) -> Result<bool> {
    sin_preguntar(|| format!("{pregunta} Sin terminal hace falta --si para continuar: no se modificó nada."))?;
    Ok(Confirm::with_theme(&ColorfulTheme::default()).with_prompt(pregunta).default(true).interact()?)
}

fn banner() {
    let ancho = 62;
    let linea = "═".repeat(ancho);
    println!("{}", style(format!("╔{linea}╗")).cyan());
    let centrar = |t: &str| {
        let largo = t.chars().count();
        let izq = (ancho - largo) / 2;
        format!("║{}{}{}║", " ".repeat(izq), t, " ".repeat(ancho - largo - izq))
    };
    println!("{}", style(centrar("⚙  MANTIS TOOLBOX")).cyan().bold());
    println!("{}", style(centrar("Herramientas de desarrollo")).cyan());
    println!("{}", style(format!("╚{linea}╝")).cyan());
    println!("{}", style(format!("v{}", env!("CARGO_PKG_VERSION"))).dim());
}

fn describir(b: &Backup, dropbox: &Path) -> String {
    format!(
        "{}  {:>10}  {}",
        style(b.fecha.format("%d/%m/%Y %H:%M")).bold(),
        formatear_tamanio(b.tamanio),
        style(b.describir_origen(Some(dropbox))).dim()
    )
}

fn avisar_si_viejo(b: &Backup) {
    let dias = (Local::now().naive_local() - b.fecha).num_days();
    if dias > DIAS_BACKUP_VIEJO {
        aviso(format!("El último backup encontrado tiene {dias} días de antigüedad."));
    }
}

fn pausa_final() {
    if sin_terminal() {
        return;
    }
    println!();
    println!("{}", style("Presioná Enter para salir...").dim());
    let _ = Term::stdout().read_line();
}

/// Al finalizar una acción del menú, permite ejecutar otra sin reiniciar el programa.
fn volver_al_menu() -> Result<bool> {
    println!();
    let eleccion = Select::with_theme(&ColorfulTheme::default())
        .with_prompt("¿Qué querés hacer ahora?")
        .items(&["Volver al menú principal", "Salir"])
        .default(0)
        .interact()?;
    Ok(eleccion == 0)
}

/// Ayuda de `--help`: tiene que alcanzar para que una IA o un script usen el programa sin conocerlo.
const AYUDA: &str = r"Mantis Toolbox: restaura y actualiza bases SQL de clientes Mantis y arma las versiones Win y Web.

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

#[tokio::main]
async fn main() {
    // `winforms ...` es no interactivo (para scripts): no muestra banner ni espera una tecla.
    let args: Vec<String> = env::args().skip(1).collect();
    // Antes que nada: la ayuda no depende de la configuración ni muestra banner o pausa
    if matches!(args.first().map(String::as_str), Some("--help" | "-h" | "/?" | "help")) {
        println!("{AYUDA}\nConfiguración en uso: {}", config::ruta_archivo().display());
        return;
    }
    if matches!(args.first().map(String::as_str), Some("winforms" | "win")) {
        std::process::exit(winforms::cli(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("web") {
        std::process::exit(web::cli(&args[1..]));
    }
    let _ = console::Term::stdout().set_title("Mantis Toolbox");
    banner();

    loop {
        let mut desde_menu = false;
        let codigo = match ejecutar(&mut desde_menu).await {
            Ok(()) => 0,
            // Escape en una lista: directo al menú principal, sin preguntar
            Err(e) if e.is::<Volver>() => {
                if !desde_menu {
                    std::process::exit(0);
                }
                let _ = console::Term::stdout().clear_screen();
                banner();
                continue;
            }
            Err(e) if e.is::<FaltaDato>() => {
                println!();
                println!("{} {e}", style("✖ FALTA:").red().bold());
                2
            }
            Err(e) => {
                println!();
                println!("{} {}", style("✖ ERROR:").red().bold(), style(format!("{e}")).red());
                for causa in e.chain().skip(1) {
                    println!("    {} {}", style("causa:").red().dim(), causa);
                }
                1
            }
        };

        if !desde_menu {
            // Las ejecuciones directas por parámetros conservan su comportamiento.
            pausa_final();
            std::process::exit(codigo);
        }

        match volver_al_menu() {
            Ok(true) => {
                let _ = console::Term::stdout().clear_screen();
                banner();
                continue;
            }
            Ok(false) => std::process::exit(codigo),
            Err(e) => {
                aviso(format!("No se pudo leer la opción: {e}"));
                std::process::exit(1);
            }
        }
    }
}

async fn ejecutar(desde_menu: &mut bool) -> Result<()> {
    let tema = ColorfulTheme::default();

    // ── 0. Qué hacer (si no vino por parámetro) ───────────────────────────
    let mut primera = true;
    let mut opt = loop {
        // Al volver de un submenú se redibuja la pantalla, para que no se acumule el historial
        if !primera {
            let _ = Term::stdout().clear_screen();
            banner();
        }
        primera = false;
        let mut opt = leer_opciones()?;
        if opt.abrir_config {
            config::menu_configuracion().await?;
            return Ok(());
        }
        if opt.actualizar.is_some() || opt.cliente.is_some() || opt.restaurar_local || opt.listar {
            break opt;
        }
        sin_preguntar(|| "Sin terminal indicá qué hacer por parámetros (usá --help).".into())?;
        *desde_menu = true;
        println!();
        let eleccion = Select::with_theme(&tema)
            .with_prompt("¿Qué querés hacer?")
            .items(&[
                "Restaurar bases",
                "Actualizar bases del servidor",
                "Armado de versiones Win",
                "Armado de versiones Web",
                "Configuración (rutas y conexión a SQL)",
                "Salir",
            ])
            .default(0)
            .interact()?;
        match eleccion {
            0 => {
                println!();
                let carpeta_local = match &opt.backups_locales {
                    Some(c) => format!("Bases desde la carpeta local ({})", c.display()),
                    None => "Bases desde la carpeta local (sin configurar)".to_string(),
                };
                let sub = Select::with_theme(&tema)
                    .with_prompt("Restaurar")
                    .items(&[
                        "Clientes desde Dropbox, elegidos de la lista (Comun + ContAgro, último backup)".to_string(),
                        "Clientes desde Dropbox, ingresando el número (Comun + ContAgro, último backup)".to_string(),
                        carpeta_local,
                        "Volver".to_string(),
                    ])
                    .default(0)
                    .interact()?;
                match sub {
                    0 => break opt,
                    1 => {
                        let entrada = loop {
                            let entrada: String = Input::with_theme(&tema)
                                .with_prompt("Número de cliente (ej: 47 o 0047; varios separados por coma: 21,47)")
                                .interact_text()?;
                            let error = entrada
                                .split(',')
                                .filter(|s| !s.trim().is_empty())
                                .find_map(|s| normalizar_cliente(s).err());
                            match error {
                                Some(e) => aviso(e.to_string()),
                                None if entrada.trim().trim_matches(',').is_empty() => {
                                    aviso("Ingresá al menos un número de cliente.")
                                }
                                None => break entrada,
                            }
                        };
                        opt.cliente = Some(entrada);
                        break opt;
                    }
                    2 => {
                        if opt.backups_locales.is_none() {
                            aviso("Primero configurá la \"Carpeta de bases locales\" en el menú Configuración.");
                            if Confirm::with_theme(&tema)
                                .with_prompt("¿Abrir la configuración ahora?")
                                .default(true)
                                .interact()?
                            {
                                config::menu_configuracion().await?;
                            }
                            continue; // vuelve al menú con la configuración recargada
                        }
                        opt.restaurar_local = true;
                        break opt;
                    }
                    _ => continue,
                }
            }
            1 => {
                println!();
                let sub = Select::with_theme(&tema)
                    .with_prompt("Actualizar")
                    .items(&[
                        "Todas las bases del servidor",
                        "Todas las bases de un cliente",
                        "Una sola base",
                        "Volver",
                    ])
                    .default(0)
                    .interact()?;
                let alcance = match sub {
                    0 => Alcance::Todas,
                    1 => Alcance::Cliente(None),
                    2 => Alcance::Base(None),
                    _ => continue,
                };
                opt.actualizar = Some(alcance);
                break opt;
            }
            2 => {
                winforms::menu()?;
                return Ok(()); // el bucle principal ofrece volver al menú
            }
            3 => {
                web::menu()?;
                return Ok(());
            }
            4 => config::menu_configuracion().await?, // y vuelve al menú con la config nueva
            _ => std::process::exit(0),
        }
    };
    // Solo "Clientes desde Dropbox" usa Dropbox
    let usa_dropbox = opt.actualizar.is_none() && !opt.restaurar_local && !opt.listar;
    // Actualizar sin scripts no tiene sentido; restaurar sí (se restaura sin actualizar)
    let solo_servidor = opt.actualizar.is_some();

    // ── 1. Verificaciones iniciales ───────────────────────────────────────
    titulo("Verificando entorno");
    if let Some(e) = opt.error_conexion.take() {
        return Err(e);
    }
    if opt.config_existe {
        info(format!("Configuración: {}", config::ruta_archivo().display()));
    } else {
        info("Configuración: valores por defecto (se pueden cambiar en el menú Configuración)");
    }
    if usa_dropbox {
        if !opt.dropbox.is_dir() {
            bail!(
                "No se encontró la carpeta de Dropbox en {}. Indicá otra con --dropbox o la variable MANTIS_DROPBOX.",
                opt.dropbox.display()
            );
        }
        ok(format!("Dropbox: {}", opt.dropbox.display()));
    }

    let mut conexion = sql::conectar(&opt.servidor).await?;
    let version = sql::version_servidor(&mut conexion).await.unwrap_or_default();
    ok(format!(
        "SQL Server {} ({}): {}",
        opt.servidor,
        opt.servidor.describir_auth(),
        style(version).dim()
    ));

    // Scripts de actualización (si faltan, se restaura igual pero sin actualizar)
    let (script_comun, script_contagro) = if opt.sin_actualizar {
        info("Actualización desactivada (--sin-actualizar)");
        (None, None)
    } else if !opt.scripts.is_dir() {
        if solo_servidor {
            bail!("No se encontró la carpeta de scripts {} (usá --scripts RUTA).", opt.scripts.display());
        }
        aviso(format!(
            "No se encontró la carpeta de scripts {}: las bases se restaurarán sin actualizar (usá --scripts RUTA).",
            opt.scripts.display()
        ));
        (None, None)
    } else {
        let sc = actualizar::ultimo_script(&opt.scripts, actualizar::TipoScript::Comun)?;
        let sa = actualizar::ultimo_script(&opt.scripts, actualizar::TipoScript::ContAgro)?;
        for (nombre, s) in [("Comun", &sc), ("ContAgro", &sa)] {
            match s {
                Some(s) => ok(format!(
                    "Script {nombre}: versión {}  {}",
                    style(s.version).bold(),
                    style(s.ruta.strip_prefix(&opt.scripts).unwrap_or(&s.ruta).display()).dim()
                )),
                None => aviso(format!("No hay script acumulado de {nombre} en {}", opt.scripts.display())),
            }
        }
        (sc, sa)
    };

    if opt.listar {
        drop(conexion);
        return listar_bases(&opt, &script_comun, &script_contagro).await;
    }
    if let Some(alcance) = opt.actualizar.clone() {
        drop(conexion);
        return modo_actualizar(&opt, alcance, &script_comun, &script_contagro).await;
    }
    if opt.restaurar_local {
        drop(conexion);
        return modo_restaurar_local(&opt, &script_comun, &script_contagro).await;
    }

    // ── 2. Clientes ───────────────────────────────────────────────────────
    titulo("Clientes");
    let (mut clientes, escaneo) = match &opt.cliente {
        Some(c) => (
            c.split(',')
                .filter(|s| !s.trim().is_empty())
                .map(normalizar_cliente)
                .collect::<Result<Vec<_>>>()?,
            None,
        ),
        None => {
            sin_preguntar(|| "Falta el número de cliente: --cliente N (ej: 47, o varios: 21,47).".into())?;
            let dropbox = opt.dropbox.clone();
            let escaneo = tokio::task::spawn_blocking(move || buscar::escanear_dropbox(&dropbox)).await?;
            let clientes = elegir_clientes_dropbox(&escaneo, &opt.dropbox)?;
            (clientes, Some(escaneo))
        }
    };
    clientes.sort();
    clientes.dedup();
    if clientes.is_empty() {
        bail!("Falta el número de cliente: --cliente N (ej: 47, o varios: 21,47).");
    }
    ok(format!(
        "{} {}",
        if clientes.len() == 1 { "Cliente" } else { "Clientes" },
        style(clientes.join(", ")).bold()
    ));

    // ── 3. Qué restaurar de cada cliente ──────────────────────────────────
    let mut planes = Vec::new();
    for cliente in &clientes {
        match planificar_cliente(&opt, cliente, escaneo.as_ref()).await {
            Ok(Some(p)) => planes.push(p),
            Ok(None) => {}
            // Con un solo cliente el error corta; con varios se sigue con los demás
            Err(e) if clientes.len() > 1 => aviso(format!("Cliente {cliente}: {e:#}")),
            Err(e) => return Err(e),
        }
    }
    if planes.is_empty() {
        bail!("No hay nada para restaurar.");
    }

    // ── 4. Confirmación (una sola, para todos los clientes) ───────────────
    titulo("Resumen");
    let mut hay_reemplazos = false;
    for p in &planes {
        info(format!("Cliente {}  →  {}", style(&p.cliente).bold(), opt.destino.join(&p.cliente).display()));
        for (b, base) in &p.trabajos {
            let existe = sql::existe_base(&mut conexion, base).await?;
            hay_reemplazos |= existe;
            let estado = if existe {
                style("SE REEMPLAZA (existe)").red().bold().to_string()
            } else {
                style("nueva").green().to_string()
            };
            info(format!(
                "   {}  ←  {} del {}  [{}]",
                style(base).bold(),
                formatear_tamanio(b.tamanio),
                b.fecha.format("%d/%m/%Y %H:%M"),
                estado
            ));
        }
    }
    let hay_comun = planes.iter().any(|p| p.base_comun.is_some());
    let hay_contagro = planes.iter().any(|p| p.base_contagro.is_some());
    if let (Some(s), true) = (&script_comun, hay_comun) {
        info(format!("Después se ejecuta ActualizacionComun.sql (v{}) sobre cada Comun", s.version));
    }
    if let (Some(s), true) = (&script_contagro, hay_contagro) {
        info(format!("Después se ejecuta Actualizacion.sql (v{}) sobre cada ContAgro", s.version));
    }
    if hay_reemplazos {
        aviso("Las bases marcadas se van a sobrescribir y se desconectará a quien las esté usando.");
    }
    println!();
    if !opt.sin_confirmar && !confirmar("¿Continuar con la restauración?")? {
        aviso("Operación cancelada por el usuario.");
        return Ok(());
    }
    drop(conexion);

    // ── 5. Restaurar y actualizar, cliente por cliente ────────────────────
    let inicio = Instant::now();
    let total = planes.len();
    let mut listos = Vec::new();
    let mut fallidos = Vec::new();
    for (n, plan) in planes.into_iter().enumerate() {
        if total > 1 {
            println!();
            println!(
                "{}",
                style(format!("════ Cliente {} ({} de {}) ════", plan.cliente, n + 1, total)).cyan().bold()
            );
        }
        let cliente = plan.cliente.clone();
        match restaurar_cliente(&opt, plan, &script_comun, &script_contagro).await {
            Ok(resumen) => listos.push(resumen),
            Err(e) if total > 1 => {
                aviso(format!("Cliente {cliente}: {e:#}"));
                fallidos.push(cliente);
            }
            Err(e) => return Err(e),
        }
    }

    // ── 6. Fin ────────────────────────────────────────────────────────────
    println!();
    if total > 1 {
        for l in &listos {
            ok(l);
        }
    }
    if !fallidos.is_empty() {
        bail!("Falló la restauración o la actualización de: cliente(s) {}", fallidos.join(", "));
    }
    println!(
        "{} {}",
        style("✔ LISTO").green().bold().reverse(),
        style(if total == 1 {
            format!("{} en {}", listos[0], humano(inicio.elapsed().as_secs()))
        } else {
            format!("{total} clientes restaurados en {}", humano(inicio.elapsed().as_secs()))
        })
        .green()
        .bold()
    );
    info(format!("Backups guardados en {}", opt.destino.display()));
    Ok(())
}

/// Lista los clientes que tienen backups en Dropbox y deja marcar varios con espacio.
fn elegir_clientes_dropbox(e: &buscar::Escaneo, dropbox: &Path) -> Result<Vec<String>> {
    // Nombre para mostrar: la razón social del backup completo o la carpeta del cliente en Dropbox
    let carpeta = |ruta: &Path| {
        ruta.strip_prefix(dropbox)
            .ok()
            .and_then(|r| r.parent())
            .and_then(|r| r.components().next())
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let mut clientes: std::collections::BTreeMap<String, (String, chrono::NaiveDateTime)> = Default::default();
    let todos = e
        .backups
        .iter()
        .map(|b| (b.cliente.clone(), b.fecha, carpeta(&b.ruta)))
        .chain(e.paquetes.iter().map(|p| (p.cliente.clone(), p.fecha, p.empresa.clone())));
    for (cliente, fecha, nombre) in todos {
        let actual = clientes.entry(cliente).or_insert_with(|| (nombre.clone(), fecha));
        if fecha > actual.1 || actual.0.is_empty() {
            *actual = (if nombre.is_empty() { actual.0.clone() } else { nombre }, fecha.max(actual.1));
        }
    }
    if clientes.is_empty() {
        bail!("No se encontró ningún backup de Mantis en {}.", dropbox.display());
    }
    let lista: Vec<(String, String, chrono::NaiveDateTime)> =
        clientes.into_iter().map(|(c, (n, f))| (c, n, f)).collect();
    let items: Vec<String> = lista
        .iter()
        .map(|(c, n, f)| {
            let n: String = n.chars().take(40).collect();
            format!("Cliente {c}  {n:<40}  último backup {}", f.format("%d/%m/%Y"))
        })
        .collect();
    println!();
    loop {
        let marcadas = MultiSelect::with_theme(&ColorfulTheme::default())
            .with_prompt("¿Qué clientes restaurar? (espacio marca/desmarca, Enter confirma, Esc vuelve al menú)")
            .items(&items)
            .max_length(20)
            .interact_opt()?;
        let marcadas = o_volver(marcadas)?;
        if !marcadas.is_empty() {
            return Ok(marcadas.into_iter().map(|i| lista[i].0.clone()).collect());
        }
        aviso("No marcaste ningún cliente: marcalos con la barra espaciadora y después Enter.");
    }
}

/// Lo que se va a restaurar de un cliente desde Dropbox.
struct PlanCliente {
    cliente: String,
    /// (backup, nombre de la base destino), la Comun primero
    trabajos: Vec<(Backup, String)>,
    base_comun: Option<String>,
    base_contagro: Option<String>,
}

/// Busca los backups del cliente y pregunta qué ContAgro restaurar. None si no hay nada para restaurar.
async fn planificar_cliente(
    opt: &Opciones,
    cliente: &str,
    escaneo: Option<&buscar::Escaneo>,
) -> Result<Option<PlanCliente>> {
    let tema = ColorfulTheme::default();
    titulo(&format!("Backups del cliente {cliente} en Dropbox"));
    let resultado = match escaneo {
        Some(e) => buscar::resumir_cliente(e, cliente),
        None => {
            let dropbox = opt.dropbox.clone();
            let cli = cliente.to_string();
            tokio::task::spawn_blocking(move || buscar::buscar_backups(&dropbox, &cli)).await??
        }
    };
    for a in &resultado.avisos {
        aviso(a);
    }

    if resultado.archivos_encontrados == 0 {
        bail!(
            "No se encontró ningún backup del cliente {cliente} en {}.\n      Se buscan archivos tipo 'AAAAMMDD_HHMMSS_Mantis_Comun_{cliente}.zip', 'Mantis_ContAgro_{cliente}_0001.zip'\n      o backups completos '<Razón social>_{cliente}__Bck_AAAAMMDD_HHMMSS.zip'.",
            opt.dropbox.display()
        );
    }

    match &resultado.comun {
        Some(b) => {
            ok(format!("Comun     → {}", describir(b, &opt.dropbox)));
            avisar_si_viejo(b);
        }
        None => aviso(format!("No se encontró backup de Mantis_Comun_{cliente}.")),
    }

    // Elegir ContAgro
    let contagro: Option<Backup> = if resultado.contagros.is_empty() {
        aviso(format!("No se encontró ningún backup de ContAgro para el cliente {cliente}."));
        None
    } else {
        println!();
        info(format!("ContAgro disponibles ({}):", resultado.contagros.len()));
        for (emp, b) in &resultado.contagros {
            println!("     {}  {}", style(format!("[{emp}]")).cyan().bold(), describir(b, &opt.dropbox));
        }
        println!();
        let por_defecto = if resultado.contagros.contains_key(&1) {
            1
        } else {
            *resultado.contagros.keys().next().unwrap()
        };
        let elegido = loop {
            if let Some(n) = opt.contagro {
                if n == 0 || resultado.contagros.contains_key(&n) {
                    break (n != 0).then_some(n);
                }
                bail!("No hay backups de la ContAgro {n} para el cliente {cliente}");
            }
            sin_preguntar(|| {
                format!(
                    "Falta qué ContAgro restaurar: --contagro N (0 = ninguna). Opciones: {}",
                    resultado.contagros.keys().map(|k| k.to_string()).collect::<Vec<_>>().join(", ")
                )
            })?;
            let entrada: String = Input::with_theme(&tema)
                .with_prompt(format!("¿Qué ContAgro restaurar del cliente {cliente}? (Enter = por defecto, 0 = ninguna)"))
                .default(por_defecto.to_string())
                .interact_text()?;
            match entrada.trim().parse::<u16>() {
                Ok(0) => break None,
                Ok(n) if resultado.contagros.contains_key(&n) => break Some(n),
                Ok(n) => aviso(format!(
                    "No hay backups de la ContAgro {n}. Opciones: {}",
                    resultado.contagros.keys().map(|k| k.to_string()).collect::<Vec<_>>().join(", ")
                )),
                Err(_) => aviso("Ingresá solo el número de la ContAgro (ej: 1)."),
            }
        };
        elegido.map(|n| resultado.contagros[&n].clone())
    };
    if let Some(b) = &contagro {
        avisar_si_viejo(b);
    }

    let mut trabajos: Vec<(Backup, String)> = Vec::new();
    if let Some(b) = resultado.comun.clone() {
        trabajos.push((b, format!("Mantis_Comun_{cliente}")));
    }
    if let Some(b) = contagro {
        if let TipoBase::ContAgro(emp) = b.tipo {
            trabajos.push((b, format!("Mantis_ContAgro_{cliente}_{emp:04}")));
        }
    }
    if trabajos.is_empty() {
        aviso(format!("Cliente {cliente}: no hay nada para restaurar."));
        return Ok(None);
    }
    let base_comun = resultado.comun.is_some().then(|| format!("Mantis_Comun_{cliente}"));
    let base_contagro = trabajos
        .iter()
        .find(|(b, _)| matches!(b.tipo, TipoBase::ContAgro(_)))
        .map(|(_, base)| base.clone());
    Ok(Some(PlanCliente {
        cliente: cliente.to_string(),
        trabajos,
        base_comun,
        base_contagro,
    }))
}

/// Copia (si hace falta), restaura y actualiza las bases de un cliente. Devuelve el resumen para mostrar.
async fn restaurar_cliente(
    opt: &Opciones,
    plan: PlanCliente,
    script_comun: &Option<actualizar::Script>,
    script_contagro: &Option<actualizar::Script>,
) -> Result<String> {
    let cliente = plan.cliente;
    let carpeta_cliente = opt.destino.join(&cliente);
    let mut carpeta_lista = false;

    let total = plan.trabajos.len();
    let mut restauradas = Vec::new();
    for (i, (backup, base)) in plan.trabajos.into_iter().enumerate() {
        titulo(&format!("[{}/{}] {}", i + 1, total, base));
        restaurar_un_backup(opt, &backup, &base, &carpeta_cliente, &mut carpeta_lista).await?;
        restauradas.push(base);
    }

    // Recién restauradas: las vistas se recrean siempre.
    let errores_actualizacion = actualizar_bases(
        &opt.servidor,
        plan.base_comun.as_slice(),
        plan.base_contagro.as_slice(),
        &[],
        script_comun,
        script_contagro,
        true,
    )
    .await?;
    // Restaurada pero sin actualizar: es un error (código 1) para que scripts y el MCP lo detecten
    if !errores_actualizacion.is_empty() {
        bail!(
            "{} restaurada(s), pero falló la actualización de: {}",
            restauradas.join(" + "),
            errores_actualizacion.join(", ")
        );
    }
    Ok(format!("Cliente {cliente}: {} restaurada(s)", restauradas.join(" + ")))
}

/// Crea la carpeta del cliente y le da permiso de lectura a la cuenta del servicio de SQL
/// (RESTORE lee el archivo con esa cuenta, no con la del usuario).
async fn preparar_carpeta(opt: &Opciones, carpeta_cliente: &Path) -> Result<()> {
    titulo("Preparando carpeta");
    std::fs::create_dir_all(carpeta_cliente)
        .with_context(|| format!("No se pudo crear la carpeta {}", carpeta_cliente.display()))?;
    ok(format!("Carpeta lista: {}", carpeta_cliente.display()));

    match sql::conectar(&opt.servidor).await {
        Ok(mut c) => match sql::cuenta_servicio(&mut c).await {
            Ok(Some(cuenta)) => match archivos::dar_permiso_lectura(&opt.destino, &cuenta) {
                Ok(()) => ok(format!("Permiso de lectura para el servicio de SQL ({cuenta})")),
                Err(e) => aviso(format!("No se pudo dar permiso a {cuenta} sobre la carpeta: {e}")),
            },
            _ => aviso("No se pudo determinar la cuenta del servicio de SQL Server; si el restore falla por permisos, revisá la carpeta."),
        },
        Err(e) => aviso(format!("No se pudo consultar la cuenta del servicio: {e}")),
    }
    Ok(())
}

fn esta_en_dropbox(opt: &Opciones, ruta: &Path) -> bool {
    let d = opt.dropbox.to_string_lossy().to_lowercase();
    !d.is_empty() && ruta.to_string_lossy().to_lowercase().starts_with(&d)
}

/// Backup que no está en Dropbox: se usa donde está (descomprimiendo el zip al lado), sin copiarlo.
/// `None` si hay que copiarlo: viene de Dropbox o el servicio de SQL no puede leerlo ahí.
async fn usar_en_su_lugar(opt: &Opciones, backup: &Backup) -> Option<PathBuf> {
    if esta_en_dropbox(opt, &backup.ruta) {
        return None;
    }
    let resultado: Result<PathBuf> = async {
        let archivo = if backup.es_zip() {
            let (zip, entrada) = (backup.ruta.clone(), backup.en_zip.clone());
            let (bck, extraido) = tokio::task::spawn_blocking(move || archivos::extraer_backup(&zip, entrada.as_deref())).await??;
            ok(format!("{} {}", if extraido { "Extraído" } else { "Ya estaba extraído:" }, bck.display()));
            bck
        } else {
            backup.ruta.clone()
        };
        let mut c = sql::conectar(&opt.servidor).await?;
        sql::base_en_backup(&mut c, &archivo).await?;
        Ok(archivo)
    }
    .await;
    match resultado {
        Ok(a) => {
            ok(format!("Se restaura directamente desde {}", a.display()));
            Some(a)
        }
        Err(e) => {
            aviso(format!("No se puede usar el backup en su lugar ({e}); se copia a la carpeta del cliente."));
            None
        }
    }
}

async fn copiar_y_extraer(backup: &Backup, carpeta_cliente: &Path) -> Result<PathBuf> {
    let origen = backup.ruta.clone();
    let destino = carpeta_cliente.to_path_buf();
    let (copiado, hubo_copia) =
        tokio::task::spawn_blocking(move || archivos::copiar_con_progreso(&origen, &destino)).await??;
    if hubo_copia {
        ok(format!("Copiado a {}", copiado.display()));
    } else {
        ok(format!("Ya estaba copiado: {}", copiado.display()));
    }

    if backup.es_zip() {
        let zip = copiado.clone();
        let entrada = backup.en_zip.clone();
        let (bck, extraido) =
            tokio::task::spawn_blocking(move || archivos::extraer_backup(&zip, entrada.as_deref())).await??;
        if extraido {
            ok(format!("Extraído {}", bck.display()));
        } else {
            ok(format!("Ya estaba extraído: {}", bck.display()));
        }
        Ok(bck)
    } else {
        Ok(copiado)
    }
}

/// Usa el backup donde está si es local; si no, lo copia a la carpeta del cliente y lo descomprime si es zip.
/// Verifica qué base trae adentro y lo restaura en `base`.
async fn restaurar_un_backup(opt: &Opciones, backup: &Backup, base: &str, carpeta_cliente: &Path, carpeta_lista: &mut bool) -> Result<()> {
    let t0 = Instant::now();
    let archivo_bck = match usar_en_su_lugar(opt, backup).await {
        Some(a) => a,
        None => {
            if !*carpeta_lista {
                preparar_carpeta(opt, carpeta_cliente).await?;
                *carpeta_lista = true;
            }
            copiar_y_extraer(backup, carpeta_cliente).await?
        }
    };

    // Control: la base que trae el backup por dentro debería coincidir con la del nombre del archivo
    let mut c = sql::conectar(&opt.servidor).await?;
    if let Ok(Some(original)) = sql::base_en_backup(&mut c, &archivo_bck).await {
        if !original.eq_ignore_ascii_case(base) {
            let es_comun_adentro = original.to_ascii_lowercase().starts_with("mantis_comun_");
            let es_comun_destino = base.to_ascii_lowercase().starts_with("mantis_comun_");
            if es_comun_adentro != es_comun_destino {
                aviso(format!(
                    "¡Ojo! El backup es de la base '{original}' pero por el nombre del archivo se restauraría como '{base}' (Comun ↔ ContAgro)."
                ));
                // Con --si o sin terminal no se arriesga: se cancela
                if opt.sin_confirmar
                    || sin_terminal()
                    || !Confirm::with_theme(&ColorfulTheme::default())
                        .with_prompt("¿Restaurar igual?")
                        .default(false)
                        .interact()?
                {
                    bail!("Restauración de {base} cancelada: el contenido del backup no coincide con el nombre del archivo.");
                }
            } else {
                info(format!("El backup se hizo de la base '{original}'; se restaura como '{base}'."));
            }
        }
    }
    drop(c);

    sql::restaurar(&opt.servidor, &archivo_bck, base)
        .await
        .with_context(|| format!("Falló la restauración de {base}"))?;
    ok(format!("{} restaurada en {}", style(base).bold(), humano(t0.elapsed().as_secs())));
    Ok(())
}

/// Restaurar → "Bases desde la carpeta local": se marcan uno o varios backups de la carpeta configurada
/// (o el de --archivo) y por el nombre se sabe si es Comun o ContAgro, de qué cliente y qué ContAgro.
async fn modo_restaurar_local(
    opt: &Opciones,
    script_comun: &Option<actualizar::Script>,
    script_contagro: &Option<actualizar::Script>,
) -> Result<()> {
    let tema = ColorfulTheme::default();

    // ── Elegir el backup (o las bases de un backup completo) ──────────────
    let elegidos: Vec<Backup> = match &opt.archivo {
        Some(archivo) => match buscar::analizar_archivo(archivo)? {
            buscar::Archivo::Suelto(b) => vec![b],
            buscar::Archivo::Paquete(p) => elegir_de_paquete(opt, &p).await?,
        },
        None => {
            let carpeta = opt.backups_locales.clone().context(
                "No hay carpeta de bases locales configurada: cargala en el menú Configuración (\"Carpeta de bases locales\") o usá --carpeta-local RUTA.",
            )?;
            if !carpeta.is_dir() {
                bail!(
                    "La carpeta de bases locales {} no existe. Corregila en el menú Configuración.",
                    carpeta.display()
                );
            }
            titulo(&format!("Backups en {}", carpeta.display()));
            let c2 = carpeta.clone();
            let buscar::Escaneo { backups: lista, paquetes, ignorados } =
                tokio::task::spawn_blocking(move || buscar::listar_backups(&c2)).await?;
            if !ignorados.is_empty() {
                let ejemplos: Vec<String> = ignorados
                    .iter()
                    .take(3)
                    .map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned())
                    .collect();
                aviso(format!(
                    "{} archivo(s) con nombre no reconocido se ignoran (ej: {}). El nombre tiene que ser Mantis_Comun_NNNN, Mantis_ContAgro_NNNN_EEEE o <Razón social>_NNNN__Bck_AAAAMMDD_HHMMSS.zip.",
                    ignorados.len(),
                    ejemplos.join(", ")
                ));
            }
            if lista.is_empty() && paquetes.is_empty() {
                bail!(
                    "No hay backups de Mantis en {} (archivos sin extensión o .zip/.bck/.bak llamados Mantis_Comun_NNNN... o Mantis_ContAgro_NNNN_EEEE..., o backups completos <Razón social>_NNNN__Bck_AAAAMMDD_HHMMSS.zip).",
                    carpeta.display()
                );
            }

            // Una sola lista: backups sueltos y backups completos, por cliente y del más nuevo al más viejo
            enum Opcion {
                Suelto(usize),
                Paquete(usize),
            }
            let mut opciones: Vec<(&str, chrono::NaiveDateTime, Opcion)> = lista
                .iter()
                .enumerate()
                .map(|(i, b)| (b.cliente.as_str(), b.fecha, Opcion::Suelto(i)))
                .chain(paquetes.iter().enumerate().map(|(i, p)| (p.cliente.as_str(), p.fecha, Opcion::Paquete(i))))
                .collect();
            opciones.sort_by(|a, b| a.0.cmp(b.0).then(b.1.cmp(&a.1)));
            let items: Vec<String> = opciones
                .iter()
                .map(|(_, _, o)| match o {
                    Opcion::Suelto(i) => {
                        let b = &lista[*i];
                        format!(
                            "Cliente {}  {:<15}  {}  {:>10}  {}",
                            b.cliente,
                            b.describir_tipo(),
                            b.fecha.format("%d/%m/%Y %H:%M"),
                            formatear_tamanio(b.tamanio),
                            b.describir_origen(Some(&carpeta))
                        )
                    }
                    Opcion::Paquete(i) => {
                        let p = &paquetes[*i];
                        format!(
                            "Cliente {}  {:<15}  {}  {:>10}  {}",
                            p.cliente,
                            "Backup completo",
                            p.fecha.format("%d/%m/%Y %H:%M"),
                            formatear_tamanio(p.tamanio),
                            p.ruta.strip_prefix(&carpeta).unwrap_or(&p.ruta).display()
                        )
                    }
                })
                .collect();
            sin_preguntar(|| {
                let rutas = lista.iter().map(|b| b.ruta.display().to_string()).chain(paquetes.iter().map(|p| p.ruta.display().to_string()));
                format!("Falta qué backup restaurar: --archivo RUTA. Opciones:\n    {}", rutas.collect::<Vec<_>>().join("\n    "))
            })?;
            println!();
            let marcadas = loop {
                let m = MultiSelect::with_theme(&tema)
                    .with_prompt("¿Qué backups restaurar? (espacio marca/desmarca, Enter confirma, Esc vuelve al menú)")
                    .items(&items)
                    .max_length(20)
                    .interact_opt()?;
                let m = o_volver(m)?;
                if !m.is_empty() {
                    break m;
                }
                aviso("No marcaste ningún backup: marcalos con la barra espaciadora y después Enter.");
            };
            let mut elegidos = Vec::new();
            for i in marcadas {
                match opciones[i].2 {
                    Opcion::Suelto(j) => elegidos.push(lista[j].clone()),
                    Opcion::Paquete(j) => elegidos.extend(elegir_de_paquete(opt, &paquetes[j]).await?),
                }
            }
            elegidos
        }
    };

    // Dos backups de la misma base: se restauraría una encima de la otra
    let mut vistas = std::collections::HashSet::new();
    for b in &elegidos {
        if !vistas.insert(b.nombre_base()) {
            bail!(
                "Elegiste más de un backup de {}: marcá uno solo por base (si no, el segundo pisa al primero).",
                b.nombre_base()
            );
        }
    }
    // Una base por vez, por cliente y la Comun primero (las vistas de la ContAgro apuntan a la Comun)
    let mut elegidos = elegidos;
    elegidos.sort_by(|a, b| a.cliente.cmp(&b.cliente).then(a.tipo.cmp(&b.tipo)));
    let total = elegidos.len();
    let mut restauradas = Vec::new();
    for (n, backup) in elegidos.iter().enumerate() {
        if total > 1 {
            titulo(&format!("Base {} de {}: {}", n + 1, total, backup.nombre_base()));
        }
        if restaurar_local_una(opt, backup, script_comun, script_contagro).await? {
            restauradas.push(backup.nombre_base());
        }
    }
    if total > 1 && !restauradas.is_empty() {
        println!();
        ok(format!("Restauradas: {}", restauradas.join(", ")));
    }
    Ok(())
}

/// Abre un backup completo de Mantis y pregunta si restaurar todas sus bases (por defecto) o una sola.
/// Con --si o sin terminal se restauran todas.
async fn elegir_de_paquete(opt: &Opciones, p: &buscar::Paquete) -> Result<Vec<Backup>> {
    titulo(&format!("Backup completo de {} (cliente {})", p.empresa, p.cliente));
    info(format!("Archivo: {}", p.ruta.display()));
    info("Leyendo qué bases trae (si está solo en línea, Dropbox lo descarga primero)...");
    let p2 = p.clone();
    let bases = tokio::task::spawn_blocking(move || buscar::contenido_paquete(&p2)).await??;
    for b in &bases {
        info(format!(
            "{:<11} → {}  ({})",
            b.describir_tipo(),
            style(b.nombre_base()).bold(),
            formatear_tamanio(b.tamanio)
        ));
    }
    if bases.len() == 1 || opt.sin_confirmar || sin_terminal() {
        return Ok(bases);
    }
    println!();
    // Primera opción: todas; después, cada base por separado
    let todas = bases.iter().map(|b| b.describir_tipo()).collect::<Vec<_>>().join(" + ");
    let items: Vec<String> = std::iter::once(format!("Todas las bases ({todas})"))
        .chain(bases.iter().map(|b| format!("Solo {:<11} → {}", b.describir_tipo(), b.nombre_base())))
        .collect();
    let i = Select::with_theme(&ColorfulTheme::default())
        .with_prompt("¿Qué restaurar del backup completo? (Esc vuelve al menú)")
        .items(&items)
        .default(0)
        .interact_opt()?;
    let i = o_volver(i)?;
    Ok(if i == 0 { bases } else { vec![bases[i - 1].clone()] })
}

/// Restaura una base desde un backup local: resumen, confirmación, restore y actualización.
/// Devuelve false si el usuario canceló.
async fn restaurar_local_una(
    opt: &Opciones,
    backup: &Backup,
    script_comun: &Option<actualizar::Script>,
    script_contagro: &Option<actualizar::Script>,
) -> Result<bool> {
    use actualizar::TipoScript;
    let tema = ColorfulTheme::default();
    let backup = backup.clone();
    let base = backup.nombre_base();
    let tipo_script = match backup.tipo {
        TipoBase::Comun => TipoScript::Comun,
        TipoBase::ContAgro(_) => TipoScript::ContAgro,
    };

    // ── Resumen ───────────────────────────────────────────────────────────
    titulo("Resumen");
    let mut c = sql::conectar(&opt.servidor).await?;
    info(format!("Archivo: {}", backup.describir_origen(None)));
    info(format!(
        "Backup del {}  ({})",
        backup.fecha.format("%d/%m/%Y %H:%M"),
        formatear_tamanio(backup.tamanio)
    ));
    info(format!(
        "Detectado por el nombre: {} del cliente {}  →  se restaura como {}",
        style(backup.describir_tipo()).bold(),
        style(&backup.cliente).bold(),
        style(&base).bold()
    ));
    avisar_si_viejo(&backup);
    let existe = sql::existe_base(&mut c, &base).await?;
    if existe {
        aviso(format!("{base} ya existe: se va a sobrescribir y se desconectará a quien la esté usando."));
    } else {
        info(format!("{base} no existe en el servidor: se crea nueva."));
    }

    // ContAgro del cliente que existen en el servidor (para recrearles las vistas si se restaura la Comun)
    let contagros_cliente: Vec<String> = if matches!(backup.tipo, TipoBase::Comun) {
        actualizar::listar_bases(&mut c, TipoScript::ContAgro)
            .await?
            .into_iter()
            .filter(|ca| comun_de_contagro(ca).is_some_and(|cm| cm.eq_ignore_ascii_case(&base)))
            .collect()
    } else {
        vec![]
    };
    drop(c);

    let script = match tipo_script {
        TipoScript::Comun => script_comun,
        TipoScript::ContAgro => script_contagro,
    };
    // ¿Actualizar con el último script? Según Configuración: preguntar o automático.
    let script_a_usar: Option<actualizar::Script> = match script {
        None => None, // sin scripts o --sin-actualizar
        Some(s) => {
            let nombre_script = s.ruta.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let actualizar = match opt.actualizar_local {
                config::ActualizarAlRestaurar::Automatico => {
                    info(format!(
                        "Después se ejecuta {nombre_script} (v{}) sobre {base} (actualización automática, ver Configuración)",
                        s.version
                    ));
                    true
                }
                // Con --si no se pregunta nada: se toma la respuesta por defecto (sí)
                config::ActualizarAlRestaurar::Preguntar if opt.sin_confirmar || sin_terminal() => {
                    info(format!("Después se ejecuta {nombre_script} (v{}) sobre {base}", s.version));
                    true
                }
                config::ActualizarAlRestaurar::Preguntar => {
                    println!();
                    Confirm::with_theme(&tema)
                        .with_prompt(format!(
                            "¿Actualizar {base} con el último script ({nombre_script} v{}) después de restaurar?",
                            s.version
                        ))
                        .default(true)
                        .interact()?
                }
            };
            if !actualizar {
                info(format!("{base} se restaura sin actualizar (queda en la versión del backup)."));
            }
            actualizar.then(|| s.clone())
        }
    };
    if !contagros_cliente.is_empty() {
        info(format!("Y se recrean las vistas de la Comun en: {}", contagros_cliente.join(", ")));
    }
    println!();
    if !opt.sin_confirmar && !confirmar(&format!("¿Continuar con la restauración de {base}?"))? {
        aviso(format!("Restauración de {base} cancelada por el usuario."));
        return Ok(false);
    }

    // ── Restaurar ─────────────────────────────────────────────────────────
    let inicio = Instant::now();
    let carpeta_cliente = opt.destino.join(&backup.cliente);
    titulo(&base);
    restaurar_un_backup(opt, &backup, &base, &carpeta_cliente, &mut false).await?;

    // ── Actualizar (recién restaurada: las vistas se recrean siempre) ─────
    let errores = match tipo_script {
        TipoScript::Comun => {
            actualizar_bases(&opt.servidor, &[base.clone()], &[], &contagros_cliente, &script_a_usar, &None, true).await?
        }
        TipoScript::ContAgro => {
            actualizar_bases(&opt.servidor, &[], &[base.clone()], &[], &None, &script_a_usar, true).await?
        }
    };

    println!();
    if !errores.is_empty() {
        bail!("{base} restaurada, pero falló la actualización de: {}", errores.join(", "));
    }
    println!(
        "{} {}",
        style("✔ LISTO").green().bold().reverse(),
        style(format!("{base} restaurada en {}", humano(inicio.elapsed().as_secs()))).green().bold()
    );
    Ok(true)
}

/// "Mantis_ContAgro_0047_0002" → "Mantis_Comun_0047" (mismo criterio que Mantis: caracteres 16..20).
fn comun_de_contagro(contagro: &str) -> Option<String> {
    let cliente = contagro.get(16..20)?;
    cliente
        .chars()
        .all(|c| c.is_ascii_digit())
        .then(|| format!("Mantis_Comun_{cliente}"))
}

/// Ejecuta los scripts sobre las bases indicadas (Comun primero) y recrea las vistas de la Comun
/// en cada ContAgro. Con `vistas_siempre = false` solo las recrea si la ContAgro o su Comun se actualizaron.
/// `contagros_solo_vistas`: ContAgro a las que no se les corre el script pero sí se les recrean
/// las vistas si su Comun se actualizó (caso "actualizar una sola Comun").
/// Devuelve la lista de bases con error.
async fn actualizar_bases(
    servidor: &Conexion,
    comunes: &[String],
    contagros: &[String],
    contagros_solo_vistas: &[String],
    script_comun: &Option<actualizar::Script>,
    script_contagro: &Option<actualizar::Script>,
    vistas_siempre: bool,
) -> Result<Vec<String>> {
    use actualizar::{ResultadoScript, TipoScript};

    let mut errores = Vec::new();
    let mut actualizadas: Vec<String> = Vec::new();
    let pasos = [
        (comunes, script_comun, TipoScript::Comun),
        (contagros, script_contagro, TipoScript::ContAgro),
    ];
    for (bases, script, tipo) in pasos {
        let Some(script) = script else { continue };
        for base in bases {
            titulo(&format!(
                "Actualizando {base} con {} (v{})",
                script.ruta.file_name().unwrap_or_default().to_string_lossy(),
                script.version
            ));
            let t0 = Instant::now();
            match actualizar::ejecutar_script(servidor, base, script, tipo).await {
                Ok(ResultadoScript::AlDia(v)) => {
                    ok(format!("{} ya está en la versión {v}: se saltea", style(base).bold()));
                }
                Ok(ResultadoScript::Actualizada { antes, despues }) => {
                    ok(format!(
                        "{} actualizada: versión {} → {} ({})",
                        style(base).bold(),
                        antes,
                        style(despues.map_or("?".to_string(), |n| n.to_string())).bold(),
                        humano(t0.elapsed().as_secs())
                    ));
                    actualizadas.push(base.clone());
                }
                Err(e) => {
                    println!("  {} {}", style("✖").red().bold(), style(format!("{e:#}")).red());
                    errores.push(base.clone());
                }
            }
        }
    }

    // Vistas de la Comun dentro de cada ContAgro (lo que hace Mantis después de actualizar)
    let mut c = sql::conectar(servidor).await?;
    let mut titulo_mostrado = false;
    let actualizada = |b: &str| actualizadas.iter().any(|a| a.eq_ignore_ascii_case(b));
    for base_ca in contagros.iter().chain(contagros_solo_vistas) {
        let Some(comun) = comun_de_contagro(base_ca) else {
            aviso(format!("No se reconoce el número de cliente en {base_ca}: no se recrean sus vistas."));
            continue;
        };
        let corresponde = vistas_siempre || actualizada(base_ca) || actualizada(&comun);
        if !corresponde {
            continue;
        }
        if !titulo_mostrado {
            titulo("Vistas de la Comun en la ContAgro");
            titulo_mostrado = true;
        }
        if !sql::existe_base(&mut c, &comun).await? {
            aviso(format!("No existe {comun} en el servidor: no se crearon las vistas en {base_ca}."));
            continue;
        }
        match actualizar::crear_vistas_comun(servidor, &comun, base_ca).await {
            Ok(n) => ok(format!("{n} vistas recreadas en {base_ca}")),
            Err(e) => {
                println!(
                    "  {} No se pudieron crear las vistas en {base_ca}: {}",
                    style("✖").red().bold(),
                    style(format!("{e:#}")).red()
                );
                errores.push(format!("vistas de {base_ca}"));
            }
        }
    }
    Ok(errores)
}

/// Número de cliente de una base: Mantis_Comun_NNNN / Mantis_ContAgro_NNNN_EEEE.
fn cliente_de_base(base: &str) -> Option<String> {
    let minus = base.to_ascii_lowercase();
    let n = if minus.starts_with("mantis_comun_") {
        base.get(13..17)?
    } else if minus.starts_with("mantis_contagro_") {
        base.get(16..20)?
    } else {
        return None;
    };
    n.chars().all(|c| c.is_ascii_digit()).then(|| n.to_string())
}

/// Una base del servidor con su versión actual.
struct BaseServidor {
    nombre: String,
    tipo: actualizar::TipoScript,
    version: Option<i64>,
    cliente: Option<String>,
}

impl BaseServidor {
    fn script<'a>(
        &self,
        comun: &'a Option<actualizar::Script>,
        contagro: &'a Option<actualizar::Script>,
    ) -> &'a Option<actualizar::Script> {
        match self.tipo {
            actualizar::TipoScript::Comun => comun,
            actualizar::TipoScript::ContAgro => contagro,
        }
    }

    fn pendiente(&self, sc: &Option<actualizar::Script>, sa: &Option<actualizar::Script>) -> bool {
        matches!((self.version, self.script(sc, sa)), (Some(v), Some(s)) if v < s.version as i64)
    }

    /// Estado en texto plano (para listas de selección).
    fn estado(&self, sc: &Option<actualizar::Script>, sa: &Option<actualizar::Script>) -> String {
        match (self.version, self.script(sc, sa)) {
            (None, _) => "sin tabla de versión".into(),
            (Some(v), Some(s)) if v < s.version as i64 => format!("v{v} → v{}", s.version),
            (Some(v), Some(_)) => format!("v{v} al día"),
            (Some(v), None) => format!("v{v} (sin script)"),
        }
    }

    /// Estado con color (para el resumen).
    fn estado_color(&self, sc: &Option<actualizar::Script>, sa: &Option<actualizar::Script>) -> String {
        let texto = self.estado(sc, sa);
        match (self.version, self.pendiente(sc, sa)) {
            (None, _) => style(texto).red().to_string(),
            (_, true) => style(texto).yellow().bold().to_string(),
            _ if texto.contains("al día") => style(texto).green().to_string(),
            _ => style(texto).dim().to_string(),
        }
    }
}

/// Lee todas las bases Mantis del servidor con su versión (Comun primero).
async fn inventario_bases(servidor: &Conexion) -> Result<Vec<BaseServidor>> {
    use actualizar::TipoScript;
    let mut c = sql::conectar(servidor).await?;
    let mut bases = Vec::new();
    for tipo in [TipoScript::Comun, TipoScript::ContAgro] {
        for nombre in actualizar::listar_bases(&mut c, tipo).await? {
            let version = actualizar::version_base(&mut c, &nombre, tipo).await;
            let cliente = cliente_de_base(&nombre);
            bases.push(BaseServidor { nombre, tipo, version, cliente });
        }
    }
    if bases.is_empty() {
        bail!("No se encontraron bases Mantis_Comun_* ni Mantis_ContAgro_* en {servidor}");
    }
    Ok(bases)
}

/// Lista de clientes que tienen bases en el servidor y deja elegir uno.
fn elegir_cliente(
    bases: &[BaseServidor],
    sc: &Option<actualizar::Script>,
    sa: &Option<actualizar::Script>,
) -> Result<String> {
    use std::collections::BTreeMap;
    let mut clientes: BTreeMap<&str, Vec<&BaseServidor>> = BTreeMap::new();
    for b in bases {
        if let Some(c) = &b.cliente {
            clientes.entry(c.as_str()).or_default().push(b);
        }
    }
    if clientes.is_empty() {
        bail!("No hay bases con número de cliente reconocible en el servidor");
    }
    let items: Vec<String> = clientes
        .iter()
        .map(|(cliente, bs)| {
            let n_comun = bs.iter().filter(|b| matches!(b.tipo, actualizar::TipoScript::Comun)).count();
            let n_ca = bs.len() - n_comun;
            let pend = bs.iter().filter(|b| b.pendiente(sc, sa)).count();
            let estado = if pend == 0 { "al día".to_string() } else { format!("{pend} para actualizar") };
            format!(
                "Cliente {cliente}   {n_comun} Comun + {n_ca} ContAgro   ({estado})"
            )
        })
        .collect();
    sin_preguntar(|| format!("Falta el cliente: --actualizar-cliente N. Clientes con bases: {}", clientes.keys().copied().collect::<Vec<_>>().join(", ")))?;
    let i = FuzzySelect::with_theme(&ColorfulTheme::default())
        .with_prompt("¿Qué cliente? (escribí para filtrar, ej: 0047)")
        .items(&items)
        .default(0)
        .interact()?;
    Ok(clientes.keys().nth(i).unwrap().to_string())
}

/// `--listar`: bases del servidor con su versión y si tienen actualización pendiente. No modifica nada.
async fn listar_bases(opt: &Opciones, sc: &Option<actualizar::Script>, sa: &Option<actualizar::Script>) -> Result<()> {
    titulo(&format!("Bases de {}", opt.servidor));
    let bases = inventario_bases(&opt.servidor).await?;
    for b in &bases {
        info(format!("{:<32} {}", b.nombre, b.estado_color(sc, sa)));
    }
    let pendientes = bases.iter().filter(|b| b.pendiente(sc, sa)).count();
    println!();
    ok(format!("{} base(s); {pendientes} para actualizar", bases.len()));
    Ok(())
}

/// Menú "Actualizar": todas las bases, las de un cliente o una sola.
async fn modo_actualizar(
    opt: &Opciones,
    alcance: Alcance,
    script_comun: &Option<actualizar::Script>,
    script_contagro: &Option<actualizar::Script>,
) -> Result<()> {
    use actualizar::TipoScript;
    let tema = ColorfulTheme::default();
    let (sc, sa) = (script_comun, script_contagro);

    if sc.is_none() && sa.is_none() {
        bail!("No hay scripts de actualización para ejecutar (revisá la carpeta de scripts en Configuración).");
    }

    titulo("Bases del servidor");
    let bases = inventario_bases(&opt.servidor).await?;

    let lista_clientes = || {
        let v: std::collections::BTreeSet<&str> = bases.iter().filter_map(|b| b.cliente.as_deref()).collect();
        v.into_iter().collect::<Vec<_>>().join(", ")
    };

    // ── Elegir qué bases ──────────────────────────────────────────────────
    let (seleccion, titulo_sel): (Vec<&BaseServidor>, String) = match &alcance {
        Alcance::Todas => (bases.iter().collect(), "todas las bases del servidor".into()),
        Alcance::Cliente(cliente) => {
            let cliente = match cliente {
                Some(c) => c.clone(),
                None => elegir_cliente(&bases, sc, sa)?,
            };
            let sel: Vec<_> = bases.iter().filter(|b| b.cliente.as_deref() == Some(cliente.as_str())).collect();
            if sel.is_empty() {
                bail!("El cliente {cliente} no tiene bases en {}. Clientes con bases: {}", opt.servidor, lista_clientes());
            }
            (sel, format!("las bases del cliente {cliente}"))
        }
        Alcance::Base(Some(nombre)) => {
            let b = bases
                .iter()
                .find(|b| b.nombre.eq_ignore_ascii_case(nombre.trim()))
                .with_context(|| {
                    format!(
                        "No existe la base {nombre} en {} (o no está online). Bases disponibles: {}",
                        opt.servidor,
                        bases.iter().map(|b| b.nombre.as_str()).collect::<Vec<_>>().join(", ")
                    )
                })?;
            (vec![b], b.nombre.clone())
        }
        Alcance::Base(None) => {
            sin_preguntar(|| format!("Falta la base: --base NOMBRE. Bases: {}", bases.iter().map(|b| b.nombre.as_str()).collect::<Vec<_>>().join(", ")))?;
            let cliente = elegir_cliente(&bases, sc, sa)?;
            let del_cliente: Vec<&BaseServidor> =
                bases.iter().filter(|b| b.cliente.as_deref() == Some(cliente.as_str())).collect();
            let items: Vec<String> = del_cliente
                .iter()
                .map(|b| format!("{:<32} {}", b.nombre, b.estado(sc, sa)))
                .collect();
            let i = Select::with_theme(&tema)
                .with_prompt(format!("¿Qué base del cliente {cliente}?"))
                .items(&items)
                .default(0)
                .interact()?;
            (vec![del_cliente[i]], del_cliente[i].nombre.clone())
        }
    };

    // ── Resumen ───────────────────────────────────────────────────────────
    for b in &seleccion {
        info(format!("{:<32} {}", b.nombre, b.estado_color(sc, sa)));
    }
    let pendientes = seleccion.iter().filter(|b| b.pendiente(sc, sa)).count();
    println!();
    if pendientes == 0 {
        ok(format!("Está todo al día ({titulo_sel}). No hay nada para actualizar."));
        return Ok(());
    }

    let comunes: Vec<String> = seleccion
        .iter()
        .filter(|b| matches!(b.tipo, TipoScript::Comun))
        .map(|b| b.nombre.clone())
        .collect();
    let contagros: Vec<String> = seleccion
        .iter()
        .filter(|b| matches!(b.tipo, TipoScript::ContAgro))
        .map(|b| b.nombre.clone())
        .collect();
    // Si se actualiza una Comun sin sus ContAgro (caso "una sola base"), igual hay que
    // recrearles las vistas para que vean las tablas nuevas de la Comun.
    let solo_vistas: Vec<String> = bases
        .iter()
        .filter(|b| matches!(b.tipo, TipoScript::ContAgro))
        .filter(|b| !contagros.iter().any(|c| c.eq_ignore_ascii_case(&b.nombre)))
        .filter(|b| {
            comun_de_contagro(&b.nombre)
                .is_some_and(|cm| comunes.iter().any(|c| c.eq_ignore_ascii_case(&cm)))
        })
        .map(|b| b.nombre.clone())
        .collect();

    if seleccion.len() > 1 {
        info(format!("{pendientes} de {} base(s) para actualizar; las que están al día se saltean.", seleccion.len()));
    }
    if !solo_vistas.is_empty() {
        info(format!("Luego se recrean las vistas de la Comun en: {}", solo_vistas.join(", ")));
    }
    if !opt.sin_confirmar && !confirmar(&format!("¿Actualizar {titulo_sel}?"))? {
        aviso("Operación cancelada por el usuario.");
        return Ok(());
    }

    let inicio = Instant::now();
    let errores = actualizar_bases(&opt.servidor, &comunes, &contagros, &solo_vistas, sc, sa, false).await?;

    println!();
    if errores.is_empty() {
        println!(
            "{} {}",
            style("✔ LISTO").green().bold().reverse(),
            style(format!("Actualización terminada ({titulo_sel}) en {}", humano(inicio.elapsed().as_secs())))
                .green()
                .bold()
        );
        Ok(())
    } else {
        bail!("Terminó con errores en: {}", errores.join(", "))
    }
}

fn humano(seg: u64) -> String {
    match seg {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}
