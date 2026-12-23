//! Liberar espacio en la carpeta de backups copiados: borra los backups ya descomprimidos cuyo ZIP
//! sigue al lado. Nunca borra un ZIP ni un backup que no se pueda volver a extraer.
//! Aparte, `vaciar_carpeta` (Configuración) borra todo el contenido.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use dialoguer::{theme::ColorfulTheme, Confirm};
use walkdir::WalkDir;
use zip::ZipArchive;

use crate::archivos::{barra_bytes, formatear_tamanio};
use crate::buscar::es_candidato_backup;
use crate::consola::{aviso, confirmar, info, ok, titulo};

/// Un backup descomprimido y el ZIP (con el índice de la entrada) del que se puede volver a extraer.
struct Extraido {
    tamanio: u64,
    zip: PathBuf,
    entrada: usize,
}

/// Archivos que están al lado de un ZIP que los contiene, con el mismo nombre y tamaño.
fn buscar_extraidos(carpeta: &Path) -> BTreeMap<PathBuf, Extraido> {
    let mut extraidos = BTreeMap::new();
    for e in WalkDir::new(carpeta).max_depth(3).into_iter().flatten() {
        let ruta_zip = e.path();
        if !e.file_type().is_file() || !ruta_zip.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
            continue;
        }
        // Un ZIP que no se puede abrir no sirve de respaldo: lo que haya al lado se conserva
        let Some(mut zip) = File::open(ruta_zip).ok().and_then(|f| ZipArchive::new(BufReader::new(f)).ok()) else { continue };
        for i in 0..zip.len() {
            let Ok(entrada) = zip.by_index(i) else { continue };
            let Some(nombre) = entrada.enclosed_name().and_then(|n| n.file_name().map(|n| n.to_owned())) else { continue };
            let ruta = ruta_zip.with_file_name(&nombre);
            let es_backup = es_candidato_backup(&nombre.to_string_lossy()) && ruta.extension().map_or(true, |x| !x.eq_ignore_ascii_case("zip"));
            if es_backup && fs::metadata(&ruta).is_ok_and(|m| m.is_file() && m.len() == entrada.size()) {
                extraidos.insert(ruta, Extraido { tamanio: entrada.size(), zip: ruta_zip.to_path_buf(), entrada: i });
            }
        }
    }
    extraidos
}

/// Borra el archivo solo si el ZIP se descomprime bien y da exactamente el mismo contenido.
fn borrar_si_es_recuperable(ruta: &Path, e: &Extraido) -> Result<()> {
    let mut zip = ZipArchive::new(BufReader::new(File::open(&e.zip)?))?;
    let pb = barra_bytes(e.tamanio, "Comprobando");
    let mut del_zip = pb.wrap_read(zip.by_index(e.entrada)?);
    let mut del_disco = File::open(ruta)?;
    let (mut a, mut b) = (vec![0u8; 1024 * 1024], vec![0u8; 1024 * 1024]);
    loop {
        let n = del_zip.read(&mut a)?;
        if n == 0 {
            break;
        }
        del_disco.read_exact(&mut b[..n])?;
        if a[..n] != b[..n] {
            pb.abandon();
            bail!("no es igual al que trae {}: se conserva", e.zip.display());
        }
    }
    pb.finish_and_clear();
    drop(del_disco);
    fs::remove_file(ruta)?;
    Ok(())
}

pub fn modo_limpiar(carpeta: &Path, sin_confirmar: bool) -> Result<()> {
    titulo(&format!("Liberar espacio en {}", carpeta.display()));
    if !carpeta.is_dir() {
        bail!("No existe la carpeta {}", carpeta.display());
    }
    let extraidos = buscar_extraidos(carpeta);
    if extraidos.is_empty() {
        ok("No hay backups descomprimidos que se puedan volver a extraer de su ZIP: no hay nada para borrar.");
        return Ok(());
    }
    for (ruta, e) in &extraidos {
        info(format!("{:>10}  {}", formatear_tamanio(e.tamanio), ruta.strip_prefix(carpeta).unwrap_or(ruta).display()));
    }
    let total: u64 = extraidos.values().map(|e| e.tamanio).sum();
    println!();
    info(format!("{} backup(s) descomprimidos, {}. Los ZIP se conservan: si hacen falta se vuelven a extraer.", extraidos.len(), formatear_tamanio(total)));
    if !sin_confirmar && !confirmar("¿Borrar estos archivos?")? {
        aviso("Operación cancelada por el usuario.");
        return Ok(());
    }
    let (mut liberado, mut fallidos) = (0, 0);
    for (ruta, e) in &extraidos {
        match borrar_si_es_recuperable(ruta, e) {
            Ok(()) => liberado += e.tamanio,
            Err(err) => {
                fallidos += 1;
                aviso(format!("{}: {err:#}", ruta.display()));
            }
        }
    }
    ok(format!("Se liberaron {}", formatear_tamanio(liberado)));
    if fallidos > 0 {
        bail!("{fallidos} archivo(s) no se borraron");
    }
    Ok(())
}

/// Carpeta que no se puede perder al vaciar la de backups.
pub struct Protegida {
    pub ruta: PathBuf,
    /// Tampoco se vacía una carpeta que esté adentro de esta (Dropbox, código fuente).
    pub con_su_contenido: bool,
}

/// Falla si `carpeta` es la raíz de una unidad, contiene una carpeta protegida o está dentro de una.
fn verificar_vaciable(carpeta: &Path, protegidas: &[Protegida]) -> Result<()> {
    let real = fs::canonicalize(carpeta).with_context(|| format!("No se puede abrir la carpeta {}", carpeta.display()))?;
    if real.parent().is_none() {
        bail!("{} es la raíz de una unidad: no se vacía", carpeta.display());
    }
    for p in protegidas {
        let Ok(protegida) = fs::canonicalize(&p.ruta) else { continue }; // no existe: no hay nada que cuidar
        if protegida.starts_with(&real) {
            bail!("{} es o contiene {}: no se vacía", carpeta.display(), p.ruta.display());
        }
        if p.con_su_contenido && real.starts_with(&protegida) {
            bail!("{} está dentro de {}: no se vacía", carpeta.display(), p.ruta.display());
        }
    }
    Ok(())
}

/// Lo que hay en el primer nivel de la carpeta, con su tamaño total.
fn contenido(carpeta: &Path) -> Result<Vec<(PathBuf, u64)>> {
    let mut v = Vec::new();
    for e in fs::read_dir(carpeta).with_context(|| format!("No se pudo leer {}", carpeta.display()))? {
        let ruta = e?.path();
        let tamanio = WalkDir::new(&ruta).into_iter().flatten().filter(|e| e.file_type().is_file()).filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();
        v.push((ruta, tamanio));
    }
    v.sort();
    Ok(v)
}

/// Borra lo listado. Devuelve cuántos no se pudieron borrar (en uso, sin permiso o enlaces a otra carpeta).
fn borrar(lista: &[(PathBuf, u64)]) -> usize {
    let mut fallidos = 0;
    for (ruta, _) in lista {
        let r = match fs::symlink_metadata(ruta) {
            Ok(m) if m.is_dir() => fs::remove_dir_all(ruta),
            Ok(_) => fs::remove_file(ruta),
            Err(e) => Err(e),
        };
        if let Err(e) = r {
            fallidos += 1;
            aviso(format!("No se pudo borrar {}: {e}", ruta.display()));
        }
    }
    fallidos
}

/// Configuración → «Vaciar la carpeta de backups»: borra todo lo que hay adentro, también los ZIP.
pub fn vaciar_carpeta(carpeta: &Path, protegidas: &[Protegida]) -> Result<()> {
    titulo(&format!("Vaciar {}", carpeta.display()));
    verificar_vaciable(carpeta, protegidas)?;
    let lista = contenido(carpeta)?;
    if lista.is_empty() {
        ok("La carpeta ya está vacía.");
        return Ok(());
    }
    for (ruta, tamanio) in &lista {
        info(format!("{:>10}  {}", formatear_tamanio(*tamanio), ruta.file_name().unwrap_or_default().to_string_lossy()));
    }
    let total: u64 = lista.iter().map(|(_, t)| t).sum();
    println!();
    aviso(format!("Se borra TODO ({}), también los ZIP, y no va a la Papelera. Lo que no esté en Dropbox u otra copia se pierde.", formatear_tamanio(total)));
    info("Las bases ya restauradas en SQL Server no se tocan.");
    let seguro = Confirm::with_theme(&ColorfulTheme::default())
        .with_prompt(format!("¿Vaciar {}?", carpeta.display()))
        .default(false)
        .interact()?;
    if !seguro {
        aviso("Cancelado: no se borró nada.");
        return Ok(());
    }
    let fallidos = borrar(&lista);
    if fallidos > 0 {
        bail!("{fallidos} elemento(s) no se borraron del todo");
    }
    ok(format!("Carpeta vacía: se liberaron {}", formatear_tamanio(total)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_vacia_una_carpeta_equivocada() {
        let t = tempfile::tempdir().unwrap();
        let (backups, dropbox) = (t.path().join("backups"), t.path().join("Dropbox"));
        fs::create_dir_all(backups.join("0047")).unwrap();
        fs::create_dir_all(dropbox.join("backups")).unwrap();
        let p = |ruta: &Path, con_su_contenido| [Protegida { ruta: ruta.to_path_buf(), con_su_contenido }];
        assert!(verificar_vaciable(&backups, &p(&dropbox, true)).is_ok());
        assert!(verificar_vaciable(Path::new(r"C:\"), &[]).is_err()); // raíz
        assert!(verificar_vaciable(t.path(), &p(&dropbox, false)).is_err()); // la contiene
        assert!(verificar_vaciable(&t.path().join("DROPBOX"), &p(&dropbox, false)).is_err()); // es la misma
        assert!(verificar_vaciable(&dropbox.join("backups"), &p(&dropbox, true)).is_err()); // está adentro
        assert!(verificar_vaciable(&dropbox.join("backups"), &p(&dropbox, false)).is_ok());
        assert!(verificar_vaciable(&t.path().join("no existe"), &[]).is_err());
    }

    #[test]
    fn vaciar_borra_el_contenido_y_deja_la_carpeta() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("0047/sub")).unwrap();
        fs::write(t.path().join("0047/sub/a.bck"), b"12345").unwrap();
        fs::write(t.path().join("b.zip"), b"123").unwrap();
        let lista = contenido(t.path()).unwrap();
        assert_eq!(lista.iter().map(|(_, n)| *n).collect::<Vec<_>>(), vec![5, 3]);
        assert_eq!(borrar(&lista), 0);
        assert!(t.path().is_dir() && contenido(t.path()).unwrap().is_empty());
    }
    use std::io::Write;

    fn crear_zip(ruta: &Path, entradas: &[(&str, &[u8])]) {
        let mut zw = zip::ZipWriter::new(File::create(ruta).unwrap());
        for (n, c) in entradas {
            zw.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            zw.write_all(c).unwrap();
        }
        zw.finish().unwrap();
    }

    #[test]
    fn borra_solo_lo_que_se_puede_volver_a_extraer() {
        let t = tempfile::tempdir().unwrap();
        let c = t.path().join("0047");
        fs::create_dir_all(&c).unwrap();
        crear_zip(&c.join("comun.zip"), &[("Mantis_Comun_0047.bck", b"comun"), ("notas.txt", b"notas")]);
        crear_zip(&c.join("contagro.zip"), &[("Mantis_ContAgro_0047_0001", b"original")]);
        crear_zip(&c.join("otro.zip"), &[("Mantis_ContAgro_0047_0002.bak", b"largo distinto")]);
        fs::write(c.join("Mantis_Comun_0047.bck"), b"comun").unwrap();
        fs::write(c.join("notas.txt"), b"notas").unwrap(); // no es un backup
        fs::write(c.join("Mantis_ContAgro_0047_0001"), b"cambiado").unwrap(); // mismo tamaño, otro contenido
        fs::write(c.join("Mantis_ContAgro_0047_0002.bak"), b"x").unwrap(); // otro tamaño
        fs::write(c.join("Mantis_Comun_0047.bak"), b"sin zip").unwrap();

        assert_eq!(buscar_extraidos(t.path()).len(), 2);
        assert!(modo_limpiar(t.path(), true).is_err()); // avisa que uno se conservó
        assert!(!c.join("Mantis_Comun_0047.bck").exists());
        for n in ["comun.zip", "contagro.zip", "otro.zip", "notas.txt", "Mantis_ContAgro_0047_0001", "Mantis_ContAgro_0047_0002.bak", "Mantis_Comun_0047.bak"] {
            assert!(c.join(n).exists(), "{n}");
        }
    }

    #[test]
    fn un_zip_danado_no_habilita_a_borrar() {
        let t = tempfile::tempdir().unwrap();
        let (zip, bck) = (t.path().join("a.zip"), t.path().join("Mantis_Comun_0047.bck"));
        let contenido = b"contenido del backup".repeat(50);
        crear_zip(&zip, &[("Mantis_Comun_0047.bck", &contenido)]);
        fs::write(&bck, &contenido).unwrap();
        let mut bytes = fs::read(&zip).unwrap();
        for b in &mut bytes[52..60] {
            *b ^= 0xFF; // daña los datos comprimidos sin tocar el índice
        }
        fs::write(&zip, bytes).unwrap();
        assert!(modo_limpiar(t.path(), true).is_err());
        assert!(bck.exists());
    }
}
