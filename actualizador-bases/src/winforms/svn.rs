//! Commit SVN de los archivos de la versión (AssemblyInfo.cs y los acumulativos SQL).
//!
//! `C:\mantis\desarrollo` es una copia de trabajo de Subversion. Si hay un `svn.exe` se automatiza
//! (estado, add y commit); si solo está TortoiseSVN, se abre su diálogo de commit con el mensaje
//! cargado y el usuario lo confirma ahí (la herramienta no puede saber si se llegó a commitear).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cliente {
    /// `svn.exe` de línea de comandos: automatiza add y commit.
    Cli(PathBuf),
    /// `TortoiseProc.exe`: abre el diálogo de commit.
    Tortoise(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Estado {
    SinVersionar,
    Modificado,
    SinCambios,
    Otro(char),
}

const RUTAS_SVN: [&str; 4] = [
    r"C:\Program Files\TortoiseSVN\bin\svn.exe",
    r"C:\Program Files\SlikSvn\bin\svn.exe",
    r"C:\Program Files\Subversion\bin\svn.exe",
    r"C:\Program Files (x86)\Subversion\bin\svn.exe",
];
const TORTOISE: &str = r"C:\Program Files\TortoiseSVN\bin\TortoiseProc.exe";

fn responde(exe: &Path) -> bool {
    Command::new(exe).arg("--version").arg("--quiet").output().map_or(false, |o| o.status.success())
}

/// Busca `svn.exe` (ruta configurada, PATH, instalaciones conocidas) y, si no hay, TortoiseProc.
pub fn detectar(configurado: &str) -> Option<Cliente> {
    let configurado = configurado.trim();
    let mut candidatos: Vec<PathBuf> = Vec::new();
    if !configurado.is_empty() {
        candidatos.push(PathBuf::from(configurado));
    }
    candidatos.push(PathBuf::from("svn"));
    candidatos.extend(RUTAS_SVN.iter().map(PathBuf::from));
    if let Some(c) = candidatos.into_iter().find(|c| responde(c)) {
        return Some(Cliente::Cli(c));
    }
    let t = PathBuf::from(TORTOISE);
    t.is_file().then_some(Cliente::Tortoise(t))
}

/// Interpreta la primera columna de `svn status`.
pub fn clasificar(salida: &str) -> Estado {
    match salida.lines().find(|l| !l.trim().is_empty()).and_then(|l| l.chars().next()) {
        None => Estado::SinCambios,
        Some('?') => Estado::SinVersionar,
        Some('M') | Some('A') => Estado::Modificado,
        Some(' ') => Estado::SinCambios, // solo propiedades u otra columna: no es un cambio de contenido
        Some(c) => Estado::Otro(c),
    }
}

/// "Committed revision 19520." → 19520
pub fn revision_commiteada(salida: &str) -> Option<u32> {
    let i = salida.find("Committed revision ")?;
    salida[i..].split(|c: char| !c.is_ascii_digit()).find(|s| !s.is_empty())?.parse().ok()
}

fn ejecutar(exe: &Path, copia: &Path, args: &[&OsStr]) -> Result<std::process::Output> {
    Command::new(exe)
        .current_dir(copia)
        .arg("--non-interactive")
        .args(args)
        .output()
        .with_context(|| format!("No se pudo ejecutar {}", exe.display()))
}

fn correr(exe: &Path, copia: &Path, args: &[&OsStr]) -> Result<String> {
    let o = ejecutar(exe, copia, args)?;
    if !o.status.success() {
        bail!(
            "svn devolvió error: {}
  (si pide credenciales, autenticá una vez con TortoiseSVN para que queden guardadas)",
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// La ruta está dentro de una carpeta sin versionar: `svn status` no imprime nada en stdout y avisa por
/// stderr W155007 (versiones viejas) o W155010 "node was not found" (svn 1.15, verificado). Solo se consulta
/// por archivos que existen, así que "no encontrado" significa "sin versionar".
pub fn es_ruta_sin_copia_de_trabajo(stderr: &str) -> bool {
    stderr.contains("W155007") || stderr.contains("W155010") || stderr.contains("is not a working copy")
}

pub fn estado(exe: &Path, copia: &Path, ruta: &Path) -> Result<Estado> {
    let o = ejecutar(exe, copia, &["status".as_ref(), "--".as_ref(), ruta.as_os_str()])?;
    let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    if es_ruta_sin_copia_de_trabajo(&err) {
        return Ok(Estado::SinVersionar);
    }
    if !o.status.success() {
        bail!("svn devolvió error: {}", err.trim());
    }
    Ok(clasificar(&out))
}

/// Líneas de `svn status -q` (solo archivos versionados con cambios) bajo `dir`.
pub fn cambios_locales(exe: &Path, dir: &Path) -> Result<Vec<String>> {
    let salida = correr(exe, dir, &["status".as_ref(), "-q".as_ref()])?;
    Ok(salida.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect())
}

/// Sube desde `ruta` hasta el ancestro más alto sin versionar (dentro de la copia de trabajo): lo que
/// hay que agregar para que `ruta` quede versionada.
pub fn raiz_sin_versionar(exe: &Path, copia: &Path, ruta: &Path) -> Result<PathBuf> {
    let mut actual = ruta.to_path_buf();
    while let Some(padre) = actual.parent() {
        if padre == copia || !padre.starts_with(copia) || estado(exe, copia, padre)? != Estado::SinVersionar {
            break;
        }
        actual = padre.to_path_buf();
    }
    Ok(actual)
}

/// Agrega solo `ruta` (y las carpetas intermedias sin versionar, vacías): no arrastra otros archivos de esas carpetas.
pub fn agregar(exe: &Path, copia: &Path, ruta: &Path) -> Result<()> {
    correr(exe, copia, &["add".as_ref(), "--parents".as_ref(), "--depth".as_ref(), "empty".as_ref(), "--".as_ref(), ruta.as_os_str()]).map(|_| ())
}

/// Commit de las rutas indicadas. Devuelve el número de revisión si se pudo leer.
pub fn commit(exe: &Path, copia: &Path, rutas: &[PathBuf], mensaje: &str) -> Result<(Option<u32>, String)> {
    let mut args: Vec<&OsStr> = vec!["commit".as_ref(), "-m".as_ref(), mensaje.as_ref(), "--".as_ref()];
    args.extend(rutas.iter().map(|r| r.as_os_str()));
    let salida = correr(exe, copia, &args)?;
    Ok((revision_commiteada(&salida), salida))
}

/// Abre el diálogo de commit de TortoiseSVN con el mensaje cargado y espera a que se cierre.
pub fn commit_tortoise(exe: &Path, rutas: &[PathBuf], mensaje: &str) -> Result<()> {
    let paths = rutas.iter().map(|r| r.display().to_string()).collect::<Vec<_>>().join("*");
    Command::new(exe)
        .arg("/command:commit")
        .arg(format!("/path:{paths}"))
        .arg(format!("/logmsg:{mensaje}"))
        .arg("/closeonend:0")
        .status()
        .with_context(|| format!("No se pudo ejecutar {}", exe.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clasifica_el_estado() {
        assert_eq!(clasificar("?       Mantis\\x.sql\n"), Estado::SinVersionar);
        assert_eq!(clasificar("M       Mantis\\Properties\\AssemblyInfo.cs"), Estado::Modificado);
        assert_eq!(clasificar(""), Estado::SinCambios);
        assert_eq!(clasificar("C       conflicto.cs"), Estado::Otro('C'));
    }

    #[test]
    fn detecta_ruta_en_carpeta_sin_versionar() {
        assert!(es_ruta_sin_copia_de_trabajo("svn: warning: W155007: 'x' is not a working copy"));
        assert!(es_ruta_sin_copia_de_trabajo("svn: warning: W155010: The node 'x' was not found."));
        assert!(!es_ruta_sin_copia_de_trabajo("svn: E170013: Unable to connect"));
    }

    #[test]
    fn lee_la_revision() {
        assert_eq!(revision_commiteada("Sending  a.cs\nTransmitting file data .\nCommitted revision 19520.\n"), Some(19520));
        assert_eq!(revision_commiteada("nada"), None);
    }
}
