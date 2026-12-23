//! Salida por consola y preguntas al usuario, compartidas por todos los módulos.

use std::io::IsTerminal;

use anyhow::Result;
use console::{style, Term};
use dialoguer::{theme::ColorfulTheme, Confirm, Select};

pub fn titulo(t: &str) {
    println!();
    println!("{}", style(format!("▌ {t}")).cyan().bold());
}

pub fn ok(t: impl AsRef<str>) {
    println!("  {} {}", style("✔").green().bold(), t.as_ref());
}

pub fn aviso(t: impl AsRef<str>) {
    println!("  {} {}", style("⚠").yellow().bold(), style(t.as_ref()).yellow());
}

pub fn info(t: impl AsRef<str>) {
    println!("  {} {}", style("•").dim(), t.as_ref());
}

/// Falta un dato o una confirmación que sin terminal no se puede pedir: sale con código 2 (como `win` y `web`).
#[derive(Debug)]
pub struct FaltaDato(pub String);

impl std::fmt::Display for FaltaDato {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FaltaDato {}

/// El usuario apretó Escape en una lista: se vuelve al menú principal sin hacer nada.
#[derive(Debug)]
pub struct Volver;

impl std::fmt::Display for Volver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cancelado")
    }
}

impl std::error::Error for Volver {}

/// Resultado de una lista con Escape habilitado: None (Escape) corta y vuelve al menú.
pub fn o_volver<T>(r: Option<T>) -> Result<T> {
    r.ok_or_else(|| Volver.into())
}

/// Sin terminal (scripts, MCP) no se puede preguntar nada.
pub fn sin_terminal() -> bool {
    !std::io::stdin().is_terminal()
}

/// Llamar antes de cada pregunta: sin terminal, falla diciendo qué parámetro falta (y sus opciones).
pub fn sin_preguntar(falta: impl FnOnce() -> String) -> Result<()> {
    if sin_terminal() {
        return Err(FaltaDato(falta()).into());
    }
    Ok(())
}

/// Confirmación antes de modificar (por defecto sí); sin terminal hace falta --si.
pub fn confirmar(pregunta: &str) -> Result<bool> {
    sin_preguntar(|| format!("{pregunta} Sin terminal hace falta --si para continuar: no se modificó nada."))?;
    Ok(Confirm::with_theme(&ColorfulTheme::default()).with_prompt(pregunta).default(true).interact()?)
}

pub fn banner() {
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

pub fn pausa_final() {
    if sin_terminal() {
        return;
    }
    println!();
    println!("{}", style("Presioná Enter para salir...").dim());
    let _ = Term::stdout().read_line();
}

/// Al finalizar una acción del menú, permite ejecutar otra sin reiniciar el programa.
pub fn volver_al_menu() -> Result<bool> {
    println!();
    let eleccion = Select::with_theme(&ColorfulTheme::default())
        .with_prompt("¿Qué querés hacer ahora?")
        .items(&["Volver al menú principal", "Salir"])
        .default(0)
        .interact()?;
    Ok(eleccion == 0)
}

pub fn humano(seg: u64) -> String {
    match seg {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}
