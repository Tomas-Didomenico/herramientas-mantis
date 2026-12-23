//! Restaurar → «Bases desde la carpeta local» (o `--archivo`).

use std::time::Instant;

use anyhow::{bail, Context, Result};
use console::style;
use dialoguer::{theme::ColorfulTheme, Confirm, MultiSelect, Select};

use super::restaurar::{avisar_si_viejo, restaurar_un_backup};
use super::servidor::{actualizar_bases, comun_de_contagro};
use crate::archivos::formatear_tamanio;
use crate::buscar::{self, Backup, TipoBase};
use crate::consola::{aviso, confirmar, humano, info, o_volver, ok, sin_preguntar, sin_terminal, titulo, FaltaDato, Volver};
use crate::opciones::Opciones;
use crate::{actualizar, config, sql};

/// Restaurar → "Bases desde la carpeta local": se marcan uno o varios backups de la carpeta configurada
/// (o el de --archivo) y por el nombre se sabe si es Comun o ContAgro, de qué cliente y qué ContAgro.
pub async fn modo_restaurar_local(
    opt: &Opciones,
    script_comun: &Option<actualizar::Script>,
    script_contagro: &Option<actualizar::Script>,
) -> Result<()> {
    let tema = ColorfulTheme::default();

    // ── Elegir el backup (o las bases de un backup completo) ──────────────
    let mut fallidas: Vec<String> = Vec::new();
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
                    Opcion::Paquete(j) => match elegir_de_paquete(opt, &paquetes[j]).await {
                        Ok(bases) => elegidos.extend(bases),
                        Err(e) if e.is::<Volver>() => return Err(e),
                        Err(e) => {
                            aviso(format!("{e:#}"));
                            fallidas.push(format!("backup completo de {}", paquetes[j].cliente));
                        }
                    },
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
        match restaurar_local_una(opt, backup, script_comun, script_contagro).await {
            Ok(true) => restauradas.push(backup.nombre_base()),
            Ok(false) => {}
            // Con una sola base el error corta; con varias se sigue con las demás. Si falta --si, faltaría en todas.
            Err(e) if total > 1 && !e.is::<FaltaDato>() => {
                aviso(format!("{}: {e:#}", backup.nombre_base()));
                fallidas.push(backup.nombre_base());
            }
            Err(e) => return Err(e),
        }
    }
    if total > 1 && !restauradas.is_empty() {
        println!();
        ok(format!("Restauradas: {}", restauradas.join(", ")));
    }
    if !fallidas.is_empty() {
        bail!("Falló la restauración o la actualización de: {}", fallidas.join(", "));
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
