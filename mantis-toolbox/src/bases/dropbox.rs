//! Restaurar → «Clientes desde Dropbox»: último backup de la Comun y de una ContAgro de cada cliente.

use std::path::Path;
use std::time::Instant;

use anyhow::{bail, Result};
use console::style;
use dialoguer::{theme::ColorfulTheme, Input, MultiSelect};

use super::restaurar::{avisar_si_viejo, describir, restaurar_un_backup};
use super::servidor::actualizar_bases;
use crate::archivos::formatear_tamanio;
use crate::buscar::{self, Backup, TipoBase};
use crate::consola::{aviso, confirmar, humano, info, o_volver, ok, sin_preguntar, titulo};
use crate::opciones::{normalizar_cliente, Opciones};
use crate::{actualizar, sql};

pub async fn modo_restaurar_dropbox(
    opt: &Opciones,
    mut conexion: sql::Sql,
    script_comun: &Option<actualizar::Script>,
    script_contagro: &Option<actualizar::Script>,
) -> Result<()> {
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
        match planificar_cliente(opt, cliente, escaneo.as_ref()).await {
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
    if let (Some(s), true) = (script_comun, hay_comun) {
        info(format!("Después se ejecuta ActualizacionComun.sql (v{}) sobre cada Comun", s.version));
    }
    if let (Some(s), true) = (script_contagro, hay_contagro) {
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
        match restaurar_cliente(opt, plan, script_comun, script_contagro).await {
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
