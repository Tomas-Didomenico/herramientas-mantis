//! Compilación de la solución con Visual Studio 2008: `devenv /Rebuild Release /Out <log>`.
//!
//! Se prefiere `devenv.com` (versión de consola, misma carpeta que `devenv.exe`) porque escribe el
//! progreso en la salida estándar y espera a que termine; si no existe se usa `devenv.exe`.
//! No se migra ni se modifica ningún proyecto.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use console::style;
use regex::Regex;

use crate::config::ConfigWinforms;

/// Binarios propios que genera el Rebuild y que se reemplazan en cada versión.
/// Verificado contra el ZIP real `Version 59.2052.1.zip`: son los archivos con fecha del armado.
pub const BINARIOS: [&str; 12] = [
    "Mantis.exe",
    "MantisPdfGen.exe",
    "Commons.dll",
    "MantisAFIP.dll",
    "MantisComun.dll",
    "MantisComunWin.dll",
    "MantisContagro.dll",
    "MantisContagroWin.dll",
    "MantisFrameWorK.dll",
    "Resources.dll",
    "Mantis.XmlSerializers.dll",
    "MantisAFIP.XmlSerializers.dll",
];

/// `MantisPdfGen.csproj` compila a su propia `bin\Release`; `Mantis.exe` lo referencia y MSBuild lo
/// copia a `build`. Se comprueba también la salida original.
const PDFGEN_SALIDA: [&str; 6] = ["MantisPdfGen", "MantisPdfGen", "MantisPdfGen", "bin", "Release", "MantisPdfGen.exe"];

#[derive(Debug)]
pub struct Resultado {
    pub exito: bool,
    pub codigo: Option<i32>,
    pub duracion: Duration,
    pub proyectos: Option<(u32, u32)>, // (correctos, fallidos) según "Rebuild All: X succeeded, Y failed"
}

/// `devenv.com` junto a `devenv.exe` si existe.
pub fn ejecutable(cfg: &ConfigWinforms) -> PathBuf {
    let exe = PathBuf::from(&cfg.visual_studio);
    let com = exe.with_extension("com");
    if com.is_file() { com } else { exe }
}

/// Argumentos del comando (para mostrarlos en el dry-run).
pub fn argumentos(cfg: &ConfigWinforms, log: &Path) -> Vec<String> {
    vec![cfg.solucion.clone(), "/Rebuild".into(), "Release".into(), "/Out".into(), log.display().to_string()]
}

/// Herramientas necesarias antes de compilar. Devuelve los problemas encontrados.
pub fn verificar_herramientas(cfg: &ConfigWinforms) -> Vec<String> {
    let mut p = Vec::new();
    if !Path::new(&cfg.solucion).is_file() {
        p.push(format!("No existe la solución {}", cfg.solucion));
    }
    let exe = ejecutable(cfg);
    if !exe.is_file() {
        p.push(format!("No existe Visual Studio 2008: {}", exe.display()));
    } else if let Some(ide) = exe.parent() {
        // El PostBuild de Mantis.csproj usa editbin.exe de las herramientas de C++ (IDE\..\..\VC\bin)
        let editbin = ide.join("..").join("..").join("VC").join("bin").join("editbin.exe");
        if !editbin.is_file() {
            p.push(format!("Falta editbin.exe (herramientas de C++ de VS 2008), que usa el PostBuild de Mantis.csproj: {}", editbin.display()));
        }
    }
    if !Path::new(&cfg.build).is_dir() {
        p.push(format!("No existe la carpeta build {}", cfg.build));
    }
    p
}

/// Interpreta el log de VS: resumen "Rebuild All: X succeeded, Y failed" y líneas de error.
pub fn analizar_log(texto: &str) -> (Option<(u32, u32)>, Vec<String>) {
    let re = Regex::new(r"(\d+) succeeded, (\d+) failed").unwrap();
    let resumen = re.captures_iter(texto).last().and_then(|c| Some((c[1].parse().ok()?, c[2].parse().ok()?)));
    let errores = texto.lines().filter(|l| l.contains(": error ") || l.contains(" error CS") || l.contains("Build FAILED")).map(|l| l.trim().to_owned()).collect();
    (resumen, errores)
}

/// Lee el log de VS (ANSI/UTF-8 o UTF-16 con BOM).
pub fn leer_log(ruta: &Path) -> String {
    let b = std::fs::read(ruta).unwrap_or_default();
    if b.starts_with(&[0xFF, 0xFE]) {
        let u: Vec<u16> = b[2..].chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(&b).into_owned()
    }
}

pub fn compilar(cfg: &ConfigWinforms, log: &Path) -> Result<Resultado> {
    let problemas = verificar_herramientas(cfg);
    if !problemas.is_empty() {
        bail!("No se puede compilar:\n  - {}", problemas.join("\n  - "));
    }
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("No se pudo crear {}", dir.display()))?;
    }
    let _ = std::fs::remove_file(log);
    let inicio = Instant::now();
    let mut hijo = Command::new(ejecutable(cfg))
        .args(argumentos(cfg, log))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("No se pudo iniciar Visual Studio")?;
    // Progreso: solo los encabezados de proyecto, el resumen y los errores
    if let Some(salida) = hijo.stdout.take() {
        let mut lector = BufReader::new(salida);
        let mut linea = Vec::new();
        while lector.read_until(b'\n', &mut linea).unwrap_or(0) > 0 {
            let t = String::from_utf8_lossy(&linea).trim().to_owned();
            if t.starts_with("------") || t.contains("Rebuild All:") {
                println!("    {}", style(&t).dim());
            } else if t.contains(": error ") || t.contains("Build FAILED") {
                println!("    {}", style(&t).red());
            }
            linea.clear();
        }
    }
    let estado = hijo.wait()?;
    let duracion = inicio.elapsed();
    let (proyectos, _) = analizar_log(&leer_log(log));
    let exito = estado.success() && matches!(proyectos, Some((c, 0)) if c > 0);
    Ok(Resultado { exito, codigo: estado.code(), duracion, proyectos })
}

fn pdfgen_problemas(build: &Path, solucion: &Path) -> Vec<String> {
    let mut p = Vec::new();
    if let Some(dir) = solucion.parent() {
        let origen: PathBuf = PDFGEN_SALIDA.iter().fold(dir.to_path_buf(), |a, s| a.join(s));
        match (std::fs::read(&origen), std::fs::read(build.join("MantisPdfGen.exe"))) {
            (Ok(a), Ok(b)) if a != b => p.push(format!("MantisPdfGen.exe de build no coincide con la salida del proyecto ({})", origen.display())),
            (Err(_), _) => p.push(format!("No se encontró la salida de MantisPdfGen en {}", origen.display())),
            _ => {}
        }
    }
    p
}

/// Procedencia de `build` cuando NO se compiló en esta corrida: `Mantis.exe` debe ser el mismo que dejó la
/// compilación Release (`Mantis\obj\Release\Mantis.exe`, copiado por el PostBuild), `MantisPdfGen.exe` el de su
/// `bin\Release`, y ningún binario puede ser mucho más viejo que `Mantis.exe`. Devuelve (errores, avisos).
/// Límite: el PostBuild copia también en Debug, así que esto no distingue Debug de Release.
pub fn verificar_procedencia(build: &Path, solucion: &Path) -> (Vec<String>, Vec<String>) {
    let (mut errores, mut avisos) = (Vec::new(), Vec::new());
    if let Some(dir) = solucion.parent() {
        let release = dir.join("Mantis").join("obj").join("Release").join("Mantis.exe");
        match (std::fs::read(&release), std::fs::read(build.join("Mantis.exe"))) {
            (Ok(a), Ok(b)) if a != b => errores.push(format!("build\\Mantis.exe no coincide con {}: no viene de una compilación Release completa", release.display())),
            (Err(_), _) => errores.push(format!("No se encontró {}: no se puede comprobar que el build sea Release", release.display())),
            _ => {}
        }
    }
    errores.extend(pdfgen_problemas(build, solucion));
    if let Ok(exe) = std::fs::metadata(build.join("Mantis.exe")).and_then(|m| m.modified()) {
        let limite = exe.checked_sub(Duration::from_secs(3600)).unwrap_or(exe);
        for n in BINARIOS {
            if std::fs::metadata(build.join(n)).and_then(|m| m.modified()).map_or(false, |m| m < limite) {
                avisos.push(format!("{n} es más de una hora anterior a Mantis.exe: puede ser de otra compilación"));
            }
        }
    }
    (errores, avisos)
}

/// Comprueba que los binarios esperados existan y sean posteriores al inicio de la compilación
/// (un archivo viejo en `build` no prueba nada). Devuelve los problemas encontrados.
pub fn verificar_binarios(build: &Path, solucion: &Path, desde: SystemTime) -> Vec<String> {
    let mut p = Vec::new();
    let margen = Duration::from_secs(5);
    let desde = desde.checked_sub(margen).unwrap_or(desde);
    for n in BINARIOS {
        let ruta = build.join(n);
        match std::fs::metadata(&ruta).and_then(|m| m.modified()) {
            Err(_) => p.push(format!("Falta {n} en {}", build.display())),
            Ok(m) if m < desde => p.push(format!("{n} no se regeneró en esta compilación (fecha anterior al inicio)")),
            Ok(_) => {}
        }
    }
    p.extend(pdfgen_problemas(build, solucion));
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpreta_el_resumen_del_log() {
        let log = "------ Rebuild All started: Project: Commons ------\r\n========== Rebuild All: 11 succeeded, 0 failed, 0 skipped ==========\r\n";
        assert_eq!(analizar_log(log).0, Some((11, 0)));
        let mal = "Foo.cs(12,5): error CS1002: ; expected\r\n========== Rebuild All: 9 succeeded, 2 failed, 0 skipped ==========";
        let (r, e) = analizar_log(mal);
        assert_eq!(r, Some((9, 2)));
        assert_eq!(e.len(), 1);
    }

    #[test]
    fn binarios_son_los_doce_del_zip_real() {
        assert_eq!(BINARIOS.len(), 12);
        assert!(BINARIOS.contains(&"MantisPdfGen.exe") && BINARIOS.contains(&"Mantis.XmlSerializers.dll"));
    }
}
