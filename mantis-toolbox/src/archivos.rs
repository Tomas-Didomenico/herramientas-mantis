//! Copia de backups a C:\Bases Clientes y extracción del .bck desde el .zip.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use indicatif::{ProgressBar, ProgressStyle};

const BUFFER: usize = 4 * 1024 * 1024;

fn barra_bytes(total: u64, etiqueta: &str) -> ProgressBar {
    let pb = ProgressBar::new(total);
    pb.set_style(
        ProgressStyle::with_template(
            "  {msg:<10} {spinner:.cyan} [{bar:40.cyan/blue}] {bytes:>10}/{total_bytes:<10} {bytes_per_sec:>12}  ETA {eta}",
        )
        .unwrap()
        .progress_chars("█▓░"),
    );
    pb.set_message(etiqueta.to_string());
    pb
}

/// Copia `origen` a `carpeta_destino`. Si ya existe un archivo con el mismo nombre
/// y tamaño se reutiliza (evita volver a bajar varios GB de Dropbox).
pub fn copiar_con_progreso(origen: &Path, carpeta_destino: &Path) -> Result<(PathBuf, bool)> {
    let nombre = origen.file_name().context("ruta de origen sin nombre de archivo")?;
    let destino = carpeta_destino.join(nombre);
    let tamanio = fs::metadata(origen)
        .with_context(|| format!("No se puede leer el archivo de origen {}", origen.display()))?
        .len();

    if let Ok(m) = fs::metadata(&destino) {
        if m.len() == tamanio {
            return Ok((destino, false));
        }
    }

    let temporal = destino.with_extension("parcial");
    let pb = barra_bytes(tamanio, "Copiando");

    let resultado = (|| -> Result<()> {
        let src = File::open(origen).with_context(|| {
            format!(
                "No se pudo abrir {}. Si es un archivo 'solo en línea' de Dropbox, verificá que Dropbox esté funcionando.",
                origen.display()
            )
        })?;
        let mut lector = pb.wrap_read(BufReader::with_capacity(BUFFER, src));
        let dst = File::create(&temporal)
            .with_context(|| format!("No se pudo crear {}", temporal.display()))?;
        let mut escritor = BufWriter::with_capacity(BUFFER, dst);
        copiar(&mut lector, &mut escritor).context("Error copiando el backup (¿espacio en disco?)")?;
        escritor.flush()?;
        Ok(())
    })();

    if let Err(e) = resultado {
        pb.abandon();
        let _ = fs::remove_file(&temporal);
        return Err(e);
    }

    let _ = fs::remove_file(&destino);
    renombrar_con_reintentos(&temporal, &destino)
        .with_context(|| format!("No se pudo renombrar {} a {}", temporal.display(), destino.display()))?;
    pb.finish();
    Ok((destino, true))
}

/// Extrae un backup del zip a la misma carpeta. Con `entrada` se extrae ese archivo (backups
/// completos de Mantis, que traen varias bases); si no, el .bck/.bak que haya, o el único archivo.
/// Devuelve la ruta extraída y si realmente hubo que extraer (false = ya estaba extraído).
pub fn extraer_backup(zip_path: &Path, entrada: Option<&str>) -> Result<(PathBuf, bool)> {
    let carpeta = zip_path.parent().context("zip sin carpeta")?;
    let archivo = File::open(zip_path).with_context(|| format!("No se pudo abrir {}", zip_path.display()))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(archivo))
        .with_context(|| format!("{} no es un zip válido o está dañado", zip_path.display()))?;

    // Buscar el archivo de backup adentro del zip
    let mut indice = None;
    for i in 0..zip.len() {
        let e = zip.by_index(i)?;
        if !e.is_file() {
            continue;
        }
        let elegido = match entrada {
            Some(nombre) => e.name() == nombre,
            None => {
                let n = e.name().to_ascii_lowercase();
                n.ends_with(".bck") || n.ends_with(".bak")
            }
        };
        if elegido {
            indice = Some(i);
            break;
        }
    }
    let indice = match (indice, entrada) {
        (Some(i), _) => i,
        (None, Some(nombre)) => bail!("El zip {} no contiene el archivo {nombre}", zip_path.display()),
        (None, None) if zip.len() == 1 => 0,
        (None, None) => bail!("El zip {} no contiene ningún archivo .bck ni .bak", zip_path.display()),
    };

    let mut entrada = zip.by_index(indice)?;
    let nombre = entrada
        .enclosed_name()
        .and_then(|p| p.file_name().map(|f| f.to_owned()))
        .context("Nombre de archivo inválido dentro del zip")?;
    let destino = carpeta.join(nombre);
    let total = entrada.size();

    if let Ok(m) = fs::metadata(&destino) {
        if m.len() == total {
            return Ok((destino, false));
        }
    }

    let temporal = destino.with_extension("parcial");
    let pb = barra_bytes(total, "Extrayendo");
    let resultado = (|| -> Result<()> {
        let dst = File::create(&temporal).with_context(|| format!("No se pudo crear {}", temporal.display()))?;
        let mut escritor = pb.wrap_write(BufWriter::with_capacity(BUFFER, dst));
        copiar(&mut entrada, &mut escritor).context("Error descomprimiendo el backup (¿zip dañado o sin espacio en disco?)")?;
        escritor.flush()?;
        Ok(())
    })();

    if let Err(e) = resultado {
        pb.abandon();
        let _ = fs::remove_file(&temporal);
        return Err(e);
    }
    let _ = fs::remove_file(&destino);
    fs::rename(&temporal, &destino)?;
    pb.finish();
    Ok((destino, true))
}

/// Dropbox o el antivirus pueden tener el archivo abierto un instante: reintenta unos segundos.
fn renombrar_con_reintentos(origen: &Path, destino: &Path) -> io::Result<()> {
    let mut intento = 0;
    loop {
        match fs::rename(origen, destino) {
            Err(_) if intento < 5 => {
                intento += 1;
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
            r => return r,
        }
    }
}

fn copiar<R: Read + ?Sized, W: Write + ?Sized>(r: &mut R, w: &mut W) -> io::Result<u64> {
    let mut buf = vec![0u8; BUFFER];
    let mut total = 0u64;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        w.write_all(&buf[..n])?;
        total += n as u64;
    }
}

/// Da permiso de lectura a la cuenta del servicio de SQL Server sobre la carpeta,
/// porque RESTORE lee el archivo con esa cuenta y no con la del usuario.
pub fn dar_permiso_lectura(carpeta: &Path, cuenta: &str) -> Result<()> {
    let salida = Command::new("icacls")
        .arg(carpeta)
        .arg("/grant")
        .arg(format!("{cuenta}:(OI)(CI)RX"))
        .arg("/Q")
        .output()
        .context("No se pudo ejecutar icacls")?;
    if !salida.status.success() {
        bail!(
            "icacls devolvió error: {}",
            String::from_utf8_lossy(&salida.stderr).trim()
        );
    }
    Ok(())
}

pub fn formatear_tamanio(bytes: u64) -> String {
    indicatif::HumanBytes(bytes).to_string()
}
