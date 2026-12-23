//! Mantis Toolbox (antes «Herramientas Mantis - Actualizador de bases»).
//!
//! 1. Lista los clientes con backups en Dropbox y se marcan uno o varios (o --cliente 21,47).
//! 2. Busca en Dropbox el último backup de Mantis_Comun_NNNN y de cada Mantis_ContAgro_NNNN_EEEE.
//! 3. Pregunta qué ContAgro restaurar (Enter = 1).
//! 4. Copia los backups a C:\Bases Clientes\NNNN, los descomprime y los restaura en el SQL local.
//! 5. Ejecuta el último ActualizacionComun.sql / Actualizacion.sql de MantisNet.Databases sobre
//!    las bases restauradas y recrea en la ContAgro las vistas de las tablas de la Comun.
//!
//! Los parámetros están en `opciones.rs` (y en `--help`).

mod actualizar;
mod archivos;
mod bases;
mod buscar;
mod config;
mod consola;
mod opciones;
mod sql;
mod versiones;
mod web;
mod winforms;

use std::env;

use anyhow::{bail, Result};
use console::{style, Term};
use dialoguer::{theme::ColorfulTheme, Confirm, Input, Select};

use consola::{aviso, banner, info, ok, pausa_final, sin_preguntar, titulo, volver_al_menu, FaltaDato, Volver};
use opciones::{leer_opciones, normalizar_cliente, Alcance, Opciones, AYUDA};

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

/// Menú principal, si la acción no vino por parámetro. `None` si ya se hizo lo elegido.
async fn elegir_accion(desde_menu: &mut bool) -> Result<Option<Opciones>> {
    let tema = ColorfulTheme::default();
    let mut primera = true;
    loop {
        // Al volver de un submenú se redibuja la pantalla, para que no se acumule el historial
        if !primera {
            let _ = Term::stdout().clear_screen();
            banner();
        }
        primera = false;
        let mut opt = leer_opciones()?;
        if opt.abrir_config {
            config::menu_configuracion().await?;
            return Ok(None);
        }
        if opt.actualizar.is_some() || opt.cliente.is_some() || opt.restaurar_local || opt.listar || opt.limpiar {
            return Ok(Some(opt));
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
                        "Liberar espacio (borrar backups ya descomprimidos; los ZIP se conservan)".to_string(),
                        "Volver".to_string(),
                    ])
                    .default(0)
                    .interact()?;
                match sub {
                    0 => return Ok(Some(opt)),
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
                        return Ok(Some(opt));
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
                        return Ok(Some(opt));
                    }
                    3 => {
                        opt.limpiar = true;
                        return Ok(Some(opt));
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
                return Ok(Some(opt));
            }
            2 => {
                winforms::menu()?;
                return Ok(None); // el bucle principal ofrece volver al menú
            }
            3 => {
                web::menu()?;
                return Ok(None);
            }
            4 => config::menu_configuracion().await?, // y vuelve al menú con la config nueva
            _ => std::process::exit(0),
        }
    }
}

async fn ejecutar(desde_menu: &mut bool) -> Result<()> {
    let Some(mut opt) = elegir_accion(desde_menu).await? else { return Ok(()) };
    if opt.limpiar {
        return bases::limpieza::modo_limpiar(&opt.destino, opt.sin_confirmar);
    }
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
        return bases::servidor::listar_bases(&opt, &script_comun, &script_contagro).await;
    }
    if let Some(alcance) = opt.actualizar.clone() {
        drop(conexion);
        return bases::servidor::modo_actualizar(&opt, alcance, &script_comun, &script_contagro).await;
    }
    if opt.restaurar_local {
        drop(conexion);
        return bases::local::modo_restaurar_local(&opt, &script_comun, &script_contagro).await;
    }
    bases::dropbox::modo_restaurar_dropbox(&opt, conexion, &script_comun, &script_contagro).await
}
