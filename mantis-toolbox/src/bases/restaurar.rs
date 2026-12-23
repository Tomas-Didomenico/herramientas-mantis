//! Restauración de un backup: usarlo en su lugar o copiarlo, descomprimirlo, verificarlo y restaurarlo.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use chrono::Local;
use console::style;
use dialoguer::{theme::ColorfulTheme, Confirm};

use crate::archivos::{self, formatear_tamanio};
use crate::buscar::Backup;
use crate::consola::{aviso, humano, info, ok, sin_terminal, titulo};
use crate::opciones::Opciones;
use crate::sql;

const DIAS_BACKUP_VIEJO: i64 = 7;

pub fn describir(b: &Backup, dropbox: &Path) -> String {
    format!(
        "{}  {:>10}  {}",
        style(b.fecha.format("%d/%m/%Y %H:%M")).bold(),
        formatear_tamanio(b.tamanio),
        style(b.describir_origen(Some(dropbox))).dim()
    )
}

pub fn avisar_si_viejo(b: &Backup) {
    let dias = (Local::now().naive_local() - b.fecha).num_days();
    if dias > DIAS_BACKUP_VIEJO {
        aviso(format!("El último backup encontrado tiene {dias} días de antigüedad."));
    }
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
pub async fn restaurar_un_backup(opt: &Opciones, backup: &Backup, base: &str, carpeta_cliente: &Path, carpeta_lista: &mut bool) -> Result<()> {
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
