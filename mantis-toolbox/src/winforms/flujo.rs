//! Flujo del armado de una versión: etapas, dependencias, orden, dry-run y ejecución.
//!
//! Tanto "Generar versión completa" como "personalizada" y los argumentos de consola usan las mismas
//! funciones: lo único que cambia es qué etapas se seleccionan.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use chrono::Local;
use console::style;
use dialoguer::{theme::ColorfulTheme, Confirm};

use crate::actualizar::TipoScript;
use crate::config::ConfigWinforms;
use crate::winforms::acumulativo as acum;
use crate::winforms::compilacion::{self, BINARIOS};
use crate::winforms::empaquetado;
use crate::winforms::svn::{self, Cliente, Estado as EstadoSvn};
use crate::winforms::validacion::{self, SQL_COMUN_DLL, SQL_CONTAGRO_DLL};
use crate::winforms::version::{self, file_version_de_pe, Version};
use crate::{aviso, info, ok, titulo};

pub const SALIDA_OK: i32 = 0;
pub const SALIDA_FALLA: i32 = 1;
pub const SALIDA_USO: i32 = 2; // argumentos inválidos, dependencias faltantes o falta de confirmación
pub const SALIDA_VALIDACION: i32 = 3;

/// Error de validación bloqueante (código de salida 3).
#[derive(Debug)]
pub struct ValidacionFallida(pub String);
impl std::fmt::Display for ValidacionFallida {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for ValidacionFallida {}

/// Etapas, en el orden en que se ejecutan siempre (sin importar cómo se seleccionaron).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Etapa {
    Preparar,
    Version,
    AcumComun,
    AcumContAgro,
    Compilar,
    Binarios,
    Scripts,
    Validar,
    Zip,
    Publicar,
    Svn,
}

impl Etapa {
    pub const TODAS: [Etapa; 11] = [
        Etapa::Preparar,
        Etapa::Version,
        Etapa::AcumComun,
        Etapa::AcumContAgro,
        Etapa::Compilar,
        Etapa::Binarios,
        Etapa::Scripts,
        Etapa::Validar,
        Etapa::Zip,
        Etapa::Publicar,
        Etapa::Svn,
    ];

    pub fn nombre(self) -> &'static str {
        match self {
            Etapa::Preparar => "Preparar carpeta de distribución desde ZIP anterior",
            Etapa::Version => "Actualizar número de versión",
            Etapa::AcumComun => "Generar acumulativo Comun",
            Etapa::AcumContAgro => "Generar acumulativo ContAgro",
            Etapa::Compilar => "Compilar solución Win",
            Etapa::Binarios => "Incorporar binarios compilados",
            Etapa::Scripts => "Incorporar scripts SQL",
            Etapa::Validar => "Validar versión",
            Etapa::Zip => "Generar ZIP",
            Etapa::Publicar => "Subir a Dropbox",
            Etapa::Svn => "Commit SVN (AssemblyInfo y acumulativos)",
        }
    }

    /// Nombre para `--pasos` (se aceptan alias).
    pub fn clave(self) -> &'static str {
        match self {
            Etapa::Preparar => "preparar",
            Etapa::Version => "versionado",
            Etapa::AcumComun => "sql-comun",
            Etapa::AcumContAgro => "sql-contagro",
            Etapa::Compilar => "compilar",
            Etapa::Binarios => "binarios",
            Etapa::Scripts => "scripts",
            Etapa::Validar => "validar",
            Etapa::Zip => "zip",
            Etapa::Publicar => "dropbox",
            Etapa::Svn => "svn",
        }
    }

    pub fn desde_clave(s: &str) -> Option<Etapa> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "preparar" => Etapa::Preparar,
            "versionado" | "version" => Etapa::Version,
            "sql-comun" | "acumulado-comun" => Etapa::AcumComun,
            "sql-contagro" | "acumulado-contagro" => Etapa::AcumContAgro,
            "compilar" => Etapa::Compilar,
            "binarios" => Etapa::Binarios,
            "scripts" | "sql-paquete" => Etapa::Scripts,
            "validar" => Etapa::Validar,
            "zip" | "empaquetar" => Etapa::Zip,
            "dropbox" | "publicar" => Etapa::Publicar,
            "svn" | "commit" => Etapa::Svn,
            _ => return None,
        })
    }

    /// Etapas de las que depende (que deben estar hechas o ser verificables en disco).
    fn dependencias(self) -> &'static [Etapa] {
        match self {
            Etapa::Compilar => &[Etapa::Version],
            Etapa::Binarios => &[Etapa::Preparar, Etapa::Compilar],
            Etapa::Scripts => &[Etapa::Preparar, Etapa::AcumComun, Etapa::AcumContAgro],
            Etapa::Validar => &[Etapa::Binarios, Etapa::Scripts],
            Etapa::Zip => &[Etapa::Validar],
            Etapa::Publicar => &[Etapa::Zip],
            Etapa::Svn => &[Etapa::Version, Etapa::AcumComun, Etapa::AcumContAgro, Etapa::Zip],
            _ => &[],
        }
    }
}

/// Etapas de cada opción del menú / atajo de consola.
pub fn etapas_completo() -> Vec<Etapa> {
    Etapa::TODAS.to_vec()
}
pub fn etapas_sql() -> Vec<Etapa> {
    vec![Etapa::AcumComun, Etapa::AcumContAgro]
}
pub fn etapas_compilar() -> Vec<Etapa> {
    vec![Etapa::Compilar]
}
pub fn etapas_empaquetar() -> Vec<Etapa> {
    vec![Etapa::Preparar, Etapa::Binarios, Etapa::Scripts, Etapa::Validar, Etapa::Zip, Etapa::Publicar]
}

// ── Detección y sugerencia de versión ────────────────────────────────────────

#[derive(Debug)]
pub struct Sugerencia {
    pub zips: Vec<(Version, PathBuf)>,
    pub zip_base: Option<(Version, PathBuf)>,
    pub ultimo_comun: Option<u32>,
    pub ultimo_contagro: Option<u32>,
    pub acumulado_comun: Option<u32>,
    pub acumulado_contagro: Option<u32>,
    pub assembly: Option<Version>,
    pub propuesta: Version,
    pub avisos: Vec<String>,
}

pub fn ruta_assembly_info(cfg: &ConfigWinforms) -> PathBuf {
    Path::new(&cfg.solucion).parent().unwrap_or(Path::new(".")).join("Mantis").join("Properties").join("AssemblyInfo.cs")
}

pub fn sugerir(cfg: &ConfigWinforms) -> Result<Sugerencia> {
    let databases = Path::new(&cfg.databases);
    // Las versiones publicadas son las de Dropbox: la carpeta de destino local (borradores, pruebas) no cuenta
    let zips = version::listar_zips(Path::new(&cfg.versiones_anteriores)).unwrap_or_default();
    let zip_base = zips.last().cloned();
    let ultimo_comun = acum::ultimo_delta(databases, TipoScript::Comun)?;
    let ultimo_contagro = acum::ultimo_delta(databases, TipoScript::ContAgro)?;
    let acumulado_comun = acum::acumulado_previo(databases, TipoScript::Comun, u32::MAX)?;
    let acumulado_contagro = acum::acumulado_previo(databases, TipoScript::ContAgro, u32::MAX)?;
    let assembly = fs::read(ruta_assembly_info(cfg)).ok().and_then(|b| version::leer_assembly(&b).ok());

    let minor = ultimo_comun.unwrap_or(0).max(zip_base.as_ref().map_or(0, |z| z.0.minor));
    let build = ultimo_contagro.unwrap_or(0).max(zip_base.as_ref().map_or(0, |z| z.0.build));
    let revision = zips.iter().filter(|z| z.0.minor == minor && z.0.build == build).map(|z| z.0.revision).max().map_or(1, |r| r + 1);
    let propuesta = Version::nueva(minor, build, revision);

    let mut avisos = Vec::new();
    if let Some((z, _)) = &zip_base {
        if minor == z.minor && build == z.build {
            avisos.push(format!("Sub-versión: no hay incrementales nuevos respecto de {z}; solo sube la Revision y ambos acumulativos quedan sin cambios."));
        }
        if build > z.build + 1 {
            avisos.push(format!("Hay {} incrementales de ContAgro posteriores al ZIP anterior ({}): se acumularán todos.", build - z.build, z.build));
        }
        if minor > z.minor + 1 {
            avisos.push(format!("Hay {} incrementales de Comun posteriores al ZIP anterior ({}).", minor - z.minor, z.minor));
        }
    } else {
        avisos.push("No se encontró ningún ZIP de versión anterior.".into());
    }
    if let Some(a) = assembly {
        if a.minor != propuesta.minor || a.build != propuesta.build {
            avisos.push(format!("AssemblyInfo.cs tiene {a}; se actualizará a {propuesta}."));
        }
    }
    avisos.push("Una carpeta SQL con número mayor no implica que esté lista para publicarse: revisá la propuesta antes de confirmar.".into());
    Ok(Sugerencia { zips, zip_base, ultimo_comun, ultimo_contagro, acumulado_comun, acumulado_contagro, assembly, propuesta, avisos })
}

// ── Contexto ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default)]
pub struct Opciones {
    pub dry_run: bool,
    pub interactivo: bool,
    /// Responde "sí" a las confirmaciones normales (no autoriza a pisar archivos existentes).
    pub si: bool,
    /// Autoriza a reemplazar carpeta de trabajo, acumulados inválidos o ZIP final existentes.
    pub reemplazar: bool,
    /// Consola: se pidió expresamente subir a Dropbox / hacer commit SVN (en el menú se pregunta).
    pub publicar_ok: bool,
    pub svn_ok: bool,
}

#[derive(Debug)]
pub enum Estado {
    Hecha,
    Omitida(String),
    Simulada,
}

pub struct Contexto {
    pub cfg: ConfigWinforms,
    pub version: Version,
    pub zip_base: Option<PathBuf>,
    pub opciones: Opciones,
    pub carpeta_trabajo: PathBuf,
    pub zip_final: PathBuf,
    assembly_original: Option<Vec<u8>>,
    compilacion_desde: Option<SystemTime>,
    /// Etapas simuladas (dry-run): las siguientes no exigen en disco lo que ellas habrían producido.
    simuladas: Vec<Etapa>,
    /// Etapas de esta corrida (ya con las dependencias incorporadas).
    plan: Vec<Etapa>,
    pub resultados: Vec<(Etapa, String, Duration)>,
    pub generados: Vec<String>,
    /// Mensaje del commit SVN (consola); en el menú se pregunta.
    pub mensaje_svn: Option<String>,
}

impl Contexto {
    pub fn nuevo(cfg: ConfigWinforms, version: Version, zip_base: Option<PathBuf>, opciones: Opciones) -> Contexto {
        let carpeta_trabajo = Path::new(&cfg.destino).join(version.nombre_carpeta());
        let zip_final = Path::new(&cfg.destino).join(version.nombre_zip());
        Contexto { cfg, version, zip_base, opciones, carpeta_trabajo, zip_final, assembly_original: None, compilacion_desde: None, simuladas: Vec::new(), plan: Vec::new(), resultados: Vec::new(), generados: Vec::new(), mensaje_svn: None }
    }

    fn base_version(&self) -> Option<Version> {
        self.zip_base.as_ref().and_then(|z| z.file_name()).and_then(|n| version::version_de_nombre_zip(&n.to_string_lossy()))
    }

    fn databases(&self) -> &Path {
        Path::new(&self.cfg.databases)
    }
    fn build(&self) -> &Path {
        Path::new(&self.cfg.build)
    }
    fn solucion(&self) -> &Path {
        Path::new(&self.cfg.solucion)
    }
    fn assembly_path(&self) -> PathBuf {
        ruta_assembly_info(&self.cfg)
    }
    fn numero(&self, t: TipoScript) -> u32 {
        if t == TipoScript::Comun { self.version.minor } else { self.version.build }
    }

    /// Confirmación: en dry-run no se pregunta; en consola solo con `--si`.
    fn confirmar(&self, pregunta: &str, defecto: bool) -> Result<bool> {
        if self.opciones.dry_run {
            return Ok(true);
        }
        if self.opciones.si && !self.opciones.interactivo {
            return Ok(true);
        }
        if self.opciones.interactivo {
            return Ok(Confirm::with_theme(&ColorfulTheme::default()).with_prompt(pregunta).default(defecto).interact()?);
        }
        bail!("{pregunta} — requiere confirmación (usá --si)")
    }

    // ── ¿La etapa ya está hecha y es válida en disco? ──
    pub fn satisfecha(&self, e: Etapa) -> bool {
        let v = self.version;
        let exe_ok = |p: &Path| fs::read(p).ok().and_then(|b| file_version_de_pe(&b)) == Some(v);
        match e {
            Etapa::Preparar => fs::read_dir(&self.carpeta_trabajo).map_or(false, |mut d| d.next().is_some()),
            Etapa::Version => fs::read(self.assembly_path()).ok().and_then(|b| version::leer_assembly(&b).ok()) == Some(v),
            Etapa::AcumComun => self.acumulado_valido(TipoScript::Comun),
            Etapa::AcumContAgro => self.acumulado_valido(TipoScript::ContAgro),
            Etapa::Compilar => exe_ok(&self.build().join("Mantis.exe")) && BINARIOS.iter().all(|n| self.build().join(n).is_file()),
            Etapa::Binarios => {
                exe_ok(&self.carpeta_trabajo.join("Mantis.exe"))
                    && BINARIOS.iter().all(|n| match (fs::read(self.build().join(n)), fs::read(self.carpeta_trabajo.join(n))) {
                        (Ok(a), Ok(b)) => a == b,
                        _ => false,
                    })
            }
            Etapa::Scripts => [(TipoScript::Comun, SQL_COMUN_DLL), (TipoScript::ContAgro, SQL_CONTAGRO_DLL)].iter().all(|(t, dll)| {
                match (fs::read(acum::ruta_acumulado(self.databases(), *t, self.numero(*t))), fs::read(self.carpeta_trabajo.join(dll))) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => false,
                }
            }),
            Etapa::Validar => self.carpeta_trabajo.is_dir() && validacion::validar_paquete(&self.carpeta_trabajo, v, self.databases(), self.zip_base.as_deref()).ok(),
            Etapa::Zip => self.zip_final.is_file(),
            Etapa::Publicar | Etapa::Svn => false, // acciones hacia afuera: nunca se dan por hechas
        }
    }

    fn acumulado_valido(&self, t: TipoScript) -> bool {
        let n = self.numero(t);
        fs::read(acum::ruta_acumulado(self.databases(), t, n)).map_or(false, |b| acum::validar(&b, t, n).0.is_empty())
    }

    /// Ordena la selección y detecta dependencias: (orden final, ya cumplidas en disco, faltantes).
    pub fn planificar(&self, seleccion: &[Etapa]) -> (Vec<Etapa>, Vec<(Etapa, Etapa)>, Vec<(Etapa, Etapa)>) {
        let mut orden: Vec<Etapa> = Etapa::TODAS.iter().copied().filter(|e| seleccion.contains(e)).collect();
        orden.dedup();
        let (mut cumplidas, mut faltantes): (Vec<(Etapa, Etapa)>, Vec<(Etapa, Etapa)>) = (Vec::new(), Vec::new());
        // Cierre transitivo: una dependencia que falta arrastra las suyas (no se baja si ya está hecha en disco)
        let mut pendientes: Vec<(Etapa, Etapa)> = orden.iter().flat_map(|&e| e.dependencias().iter().map(move |&d| (d, e))).collect();
        while let Some((d, e)) = pendientes.pop() {
            if orden.contains(&d) || cumplidas.contains(&(d, e)) || faltantes.contains(&(d, e)) {
                continue;
            }
            if self.satisfecha(d) {
                cumplidas.push((d, e));
            } else {
                faltantes.push((d, e));
                pendientes.extend(d.dependencias().iter().map(|&x| (x, d)));
            }
        }
        faltantes.sort();
        cumplidas.sort();
        (orden, cumplidas, faltantes)
    }

    /// Ejecuta la selección. Devuelve el código de salida.
    pub fn ejecutar(&mut self, seleccion: Vec<Etapa>) -> i32 {
        let t0 = Instant::now();
        let (mut orden, cumplidas, faltantes) = self.planificar(&seleccion);
        if orden.is_empty() {
            aviso("No hay etapas seleccionadas.");
            return SALIDA_USO;
        }

        titulo(&format!("Versión {} {}", self.version, if self.opciones.dry_run { "(simulación: no se modifica nada)" } else { "" }));
        info(format!("Paquete: {}", self.zip_final.display()));
        info(format!("ZIP base: {}", self.zip_base.as_ref().map_or("(ninguno)".to_owned(), |p| p.display().to_string())));
        for (d, e) in &cumplidas {
            info(format!("{} → ya está hecha y es válida (la necesita «{}»)", d.nombre(), e.nombre()));
        }
        if !faltantes.is_empty() {
            for (d, e) in &faltantes {
                aviso(format!("«{}» necesita «{}», que no está seleccionada ni existe en disco.", e.nombre(), d.nombre()));
            }
            let mut agregar = false;
            if self.opciones.interactivo {
                agregar = Confirm::with_theme(&ColorfulTheme::default()).with_prompt("¿Incorporar las etapas faltantes?").default(true).interact().unwrap_or(false);
            }
            if !agregar {
                aviso("No se ejecuta nada: seleccioná también las etapas faltantes.");
                return SALIDA_USO;
            }
            for (d, _) in &faltantes {
                if !orden.contains(d) {
                    orden.push(*d);
                }
            }
            orden.sort();
            orden = self.planificar(&orden).0;
        }
        self.plan = orden.clone();
        info(format!("Etapas: {}", orden.iter().map(|e| e.clave()).collect::<Vec<_>>().join(" → ")));

        if !self.opciones.dry_run {
            match self.confirmar(&format!("¿Armar la versión {} con estas etapas?", self.version), true) {
                Ok(true) => {}
                Ok(false) => {
                    aviso("Cancelado.");
                    return SALIDA_USO;
                }
                Err(e) => {
                    aviso(format!("{e}"));
                    return SALIDA_USO;
                }
            }
        }

        let mut codigo = SALIDA_OK;
        for e in orden {
            titulo(e.nombre());
            let t = Instant::now();
            match self.ejecutar_etapa(e) {
                Ok(estado) => {
                    let txt = match estado {
                        Estado::Hecha => "hecha".to_owned(),
                        Estado::Simulada => {
                            self.simuladas.push(e);
                            "simulada".to_owned()
                        }
                        Estado::Omitida(m) => format!("omitida ({m})"),
                    };
                    self.resultados.push((e, txt, t.elapsed()));
                }
                Err(err) => {
                    println!("  {} {}", style("✖").red().bold(), style(format!("{err:#}")).red());
                    codigo = if err.downcast_ref::<ValidacionFallida>().is_some() { SALIDA_VALIDACION } else { SALIDA_FALLA };
                    self.resultados.push((e, "FALLÓ".into(), t.elapsed()));
                    break;
                }
            }
        }
        let fallo_antes_del_zip = self.resultados.last().map_or(false, |(e, r, _)| r == "FALLÓ" && *e <= Etapa::Zip);
        if fallo_antes_del_zip {
            self.restaurar_assembly();
        }
        if codigo != SALIDA_OK {
            aviso("Se detuvieron las etapas siguientes.");
        }
        self.resumen(t0.elapsed(), codigo);
        codigo
    }

    fn resumen(&self, total: Duration, codigo: i32) {
        titulo("Resumen");
        for (e, r, d) in &self.resultados {
            let marca = if r == "FALLÓ" { style("✖").red().bold() } else { style("✔").green().bold() };
            println!("  {marca} {:<52} {r} ({}s)", e.nombre(), d.as_secs());
        }
        for g in &self.generados {
            info(g);
        }
        info(format!("Tiempo total: {}", crate::humano(total.as_secs())));
        let commiteado = self.resultados.iter().any(|(e, r, _)| *e == Etapa::Svn && r == "hecha");
        if codigo == SALIDA_OK && !self.opciones.dry_run && self.assembly_original.is_some() && !commiteado {
            info("AssemblyInfo.cs quedó modificado (no se hizo commit): revisalo y commitealo cuando corresponda.");
        }
    }

    fn restaurar_assembly(&mut self) {
        if let Some(orig) = self.assembly_original.take() {
            match fs::write(self.assembly_path(), orig) {
                Ok(()) => info("AssemblyInfo.cs restaurado a su contenido original."),
                Err(e) => aviso(format!("No se pudo restaurar AssemblyInfo.cs: {e}")),
            }
        }
    }

    fn ejecutar_etapa(&mut self, e: Etapa) -> Result<Estado> {
        match e {
            Etapa::Preparar => self.preparar(),
            Etapa::Version => self.actualizar_version(),
            Etapa::AcumComun => self.acumulado(TipoScript::Comun),
            Etapa::AcumContAgro => self.acumulado(TipoScript::ContAgro),
            Etapa::Compilar => self.compilar(),
            Etapa::Binarios => self.binarios(),
            Etapa::Scripts => self.scripts(),
            Etapa::Validar => self.validar(),
            Etapa::Zip => self.zip(),
            Etapa::Publicar => self.publicar(),
            Etapa::Svn => self.svn(),
        }
    }

    // ── Etapas ────────────────────────────────────────────────────────────

    fn preparar(&mut self) -> Result<Estado> {
        let zip = self.zip_base.clone().ok_or_else(|| anyhow!("No hay ZIP base: indicá uno con --zip-base o revisá la carpeta de versiones anteriores"))?;
        if !zip.is_file() {
            bail!("No existe el ZIP base {}", zip.display());
        }
        let existe = self.satisfecha(Etapa::Preparar);
        if existe {
            // Una carpeta de una corrida anterior puede traer archivos viejos: en el menú se pregunta (por defecto, volver a extraer)
            let volver = if self.opciones.interactivo {
                self.confirmar(&format!("{} ya existe (de una corrida anterior). ¿Borrarla y volver a extraer desde el ZIP base?", self.carpeta_trabajo.display()), true)?
            } else if self.opciones.reemplazar {
                self.confirmar(&format!("¿Borrar y volver a extraer {}?", self.carpeta_trabajo.display()), false)?
            } else {
                false
            };
            if !volver {
                aviso(format!("Se reutiliza {} tal como está (en consola, --reemplazar vuelve a extraer).", self.carpeta_trabajo.display()));
                return Ok(Estado::Omitida("ya existía, se reutiliza".into()));
            }
        }
        info(format!("{} → {}", zip.display(), self.carpeta_trabajo.display()));
        if self.opciones.dry_run {
            return Ok(Estado::Simulada);
        }
        if existe {
            fs::remove_dir_all(&self.carpeta_trabajo).with_context(|| format!("No se pudo borrar {}", self.carpeta_trabajo.display()))?;
        }
        let n = empaquetado::extraer_zip_seguro(&zip, &self.carpeta_trabajo)?;
        ok(format!("{n} archivos extraídos (el ZIP original no se modifica)"));
        Ok(Estado::Hecha)
    }

    fn actualizar_version(&mut self) -> Result<Estado> {
        let ruta = self.assembly_path();
        let original = fs::read(&ruta).with_context(|| format!("No se pudo leer {}", ruta.display()))?;
        let actual = version::leer_assembly(&original)?;
        if actual == self.version {
            return Ok(Estado::Omitida(format!("AssemblyInfo.cs ya tiene {actual}")));
        }
        let nuevo = version::aplicar_assembly(&original, self.version)?;
        info(format!("{}", ruta.display()));
        println!("    AssemblyVersion / AssemblyFileVersion: {} → {}", style(actual).red(), style(self.version).green());
        info("Es el único archivo con la versión (los demás ensamblados quedan en 1.0.0.0).");
        if self.opciones.dry_run {
            return Ok(Estado::Simulada);
        }
        if !self.confirmar("¿Modificar AssemblyInfo.cs?", true)? {
            bail!("Cancelado por el usuario: AssemblyInfo.cs no se modificó");
        }
        // Copia de seguridad: en memoria (para restaurar si algo falla) y en disco (por si se cierra el programa)
        let respaldo = std::env::temp_dir().join("MantisToolbox");
        fs::create_dir_all(&respaldo)?;
        let copia = respaldo.join(format!("AssemblyInfo.cs.{}.bak", Local::now().format("%Y%m%d_%H%M%S")));
        fs::write(&copia, &original).with_context(|| format!("No se pudo guardar el respaldo {}", copia.display()))?;
        info(format!("Respaldo: {}", copia.display()));
        fs::write(&ruta, &nuevo).with_context(|| format!("No se pudo escribir {}", ruta.display()))?;
        self.assembly_original = Some(original);
        ok("AssemblyInfo.cs actualizado");
        Ok(Estado::Hecha)
    }

    fn acumulado(&mut self, t: TipoScript) -> Result<Estado> {
        let n = self.numero(t);
        let nombre = acum::nombre_tipo(t);
        let destino = acum::ruta_acumulado(self.databases(), t, n);
        let existente = fs::read(&destino).ok();
        // Si la versión no cambia este número respecto del ZIP base (sub-versión), el acumulado no se regenera nunca
        let sin_cambio = self.base_version().map_or(false, |b| if t == TipoScript::Comun { b.minor == self.version.minor } else { b.build == self.version.build });
        if let (true, Some(b)) = (sin_cambio, &existente) {
            let (errores, _) = acum::validar(b, t, n);
            if !errores.is_empty() {
                bail!("{} no es válido ({}) y la versión {} no cambia el acumulado {nombre} respecto del ZIP base: corregilo a mano", destino.display(), errores.join("; "), self.version);
            }
            ok(format!("El acumulado {nombre} {n:04} no cambia respecto del ZIP base: se conserva ({})", destino.display()));
            return Ok(Estado::Omitida("sin cambios respecto del ZIP base".into()));
        }
        if let Some(b) = &existente {
            let (errores, _) = acum::validar(b, t, n);
            if errores.is_empty() && !self.opciones.reemplazar {
                ok(format!("Ya existe un acumulado {nombre} {n:04} válido: se reutiliza ({})", destino.display()));
                return Ok(Estado::Omitida("acumulado existente válido".into()));
            }
            if errores.is_empty() {
                info("Existe un acumulado válido pero se pidió reemplazarlo.");
            } else {
                aviso(format!("El acumulado existente no es válido: {}", errores.join("; ")));
            }
            if !self.opciones.reemplazar {
                bail!("{} ya existe y no es válido: usá --reemplazar para regenerarlo", destino.display());
            }
        }
        let plan = acum::planificar(self.databases(), t, n)?;
        info(format!(
            "Acumulado anterior: {}_{:04}  +  incrementales {}",
            t.prefijo().trim_end_matches('_'),
            plan.anterior,
            plan.deltas.iter().map(|d| format!("{d:04}")).collect::<Vec<_>>().join(", ")
        ));
        if plan.deltas.len() > 1 {
            aviso(format!("Hay {} incrementales pendientes: se agregan todos, en orden.", plan.deltas.len()));
        }
        let bytes = acum::generar(self.databases(), &plan)?;
        let (errores, avisos) = acum::validar(&bytes, t, n);
        for a in avisos {
            aviso(a);
        }
        if !errores.is_empty() {
            return Err(anyhow!(ValidacionFallida(errores.join("; "))));
        }
        info(format!("{} bytes, SHA-256 {}", bytes.len(), &empaquetado::sha256_bytes(&bytes)[..16]));
        if self.opciones.dry_run {
            info(format!("Se escribiría {}", destino.display()));
            return Ok(Estado::Simulada);
        }
        if !self.confirmar(&format!("¿Guardar {}?", destino.display()), true)? {
            bail!("Cancelado por el usuario: no se guardó el acumulado {nombre}");
        }
        if existente.is_some() && !self.confirmar("El archivo existente se va a reemplazar. ¿Confirmás?", false)? {
            bail!("Cancelado por el usuario: se conserva el acumulado existente");
        }
        acum::escribir(&destino, &bytes)?;
        self.generados.push(format!("Acumulado {nombre}: {}", destino.display()));
        ok(format!("Guardado {}", destino.display()));
        Ok(Estado::Hecha)
    }

    fn compilar(&mut self) -> Result<Estado> {
        let log = Path::new(&self.cfg.destino).join("logs").join(format!("compilacion_{}.log", Local::now().format("%Y%m%d_%H%M%S")));
        info(format!("{} {}", compilacion::ejecutable(&self.cfg).display(), compilacion::argumentos(&self.cfg, &log).join(" ")));
        let problemas = compilacion::verificar_herramientas(&self.cfg);
        if self.opciones.dry_run {
            for p in &problemas {
                aviso(p);
            }
            return Ok(Estado::Simulada);
        }
        if !self.satisfecha(Etapa::Version) {
            bail!("AssemblyInfo.cs no tiene la versión {}: compilar ahora generaría un Mantis.exe con otra versión", self.version);
        }
        if !problemas.is_empty() {
            bail!("{}", problemas.join("\n  "));
        }
        let inicio = SystemTime::now();
        let r = compilacion::compilar(&self.cfg, &log)?;
        info(format!("Log: {}", log.display()));
        if !r.exito {
            bail!("La compilación falló (código {:?}, proyectos {:?}) tras {}. Revisá el log.", r.codigo, r.proyectos, crate::humano(r.duracion.as_secs()));
        }
        ok(format!("Compilación correcta en {} ({} proyectos)", crate::humano(r.duracion.as_secs()), r.proyectos.map_or(0, |p| p.0)));
        let problemas = compilacion::verificar_binarios(self.build(), self.solucion(), inicio);
        if !problemas.is_empty() {
            bail!("La compilación terminó pero los binarios no son los esperados:\n  - {}", problemas.join("\n  - "));
        }
        let v = fs::read(self.build().join("Mantis.exe")).ok().and_then(|b| file_version_de_pe(&b));
        if v != Some(self.version) {
            bail!("Mantis.exe compilado tiene versión {v:?} y se esperaba {}", self.version);
        }
        self.compilacion_desde = Some(inicio);
        ok(format!("Mantis.exe {}", self.version));
        self.generados.push(format!("Log de compilación: {}", log.display()));
        Ok(Estado::Hecha)
    }

    fn binarios(&mut self) -> Result<Estado> {
        // Un Mantis.exe viejo en build no puede entrar al paquete: se verifica la versión antes de copiar
        if self.opciones.dry_run && self.simuladas.contains(&Etapa::Compilar) {
            info("Se copiarían los 12 binarios recién compilados (se verifican versión y fecha antes de copiar).");
            return Ok(Estado::Simulada);
        }
        let origen_exe = self.build().join("Mantis.exe");
        let v = fs::read(&origen_exe).ok().and_then(|b| file_version_de_pe(&b));
        if v != Some(self.version) {
            bail!("{} tiene versión {v:?} y se esperaba {}: compilá antes de incorporar los binarios", origen_exe.display(), self.version);
        }
        if let Some(desde) = self.compilacion_desde {
            let p = compilacion::verificar_binarios(self.build(), self.solucion(), desde);
            if !p.is_empty() {
                bail!("{}", p.join("; "));
            }
        } else if !self.opciones.dry_run {
            // No se compiló en esta corrida: hay que probar de dónde salió lo que hay en build
            let (errores, avisos) = compilacion::verificar_procedencia(self.build(), self.solucion());
            for a in avisos {
                aviso(a);
            }
            if !errores.is_empty() {
                bail!("Los binarios de build no tienen la procedencia esperada (compilá en esta corrida o revisá):\n  - {}", errores.join("\n  - "));
            }
        }
        let (mut cambian, mut iguales) = (0, 0);
        for n in BINARIOS {
            let o = self.build().join(n);
            let d = self.carpeta_trabajo.join(n);
            let nuevo = fs::read(&o).with_context(|| format!("Falta {}", o.display()))?;
            let igual = fs::read(&d).map_or(false, |a| a == nuevo);
            if igual { iguales += 1 } else { cambian += 1 }
            info(format!("{n:<34} {}", if igual { "sin cambios" } else { "se reemplaza" }));
            if !self.opciones.dry_run && !igual {
                empaquetado::copiar_exacto(&o, &d)?;
            }
        }
        if self.opciones.dry_run {
            return Ok(Estado::Simulada);
        }
        ok(format!("{cambian} binarios reemplazados, {iguales} sin cambios (el resto de la versión anterior se conserva)"));
        Ok(Estado::Hecha)
    }

    fn scripts(&mut self) -> Result<Estado> {
        for (t, dll) in [(TipoScript::Comun, SQL_COMUN_DLL), (TipoScript::ContAgro, SQL_CONTAGRO_DLL)] {
            let origen = acum::ruta_acumulado(self.databases(), t, self.numero(t));
            let etapa = if t == TipoScript::Comun { Etapa::AcumComun } else { Etapa::AcumContAgro };
            if self.opciones.dry_run && !origen.is_file() && self.simuladas.contains(&etapa) {
                info(format!("{dll}: se copiaría el acumulado que se generaría en la etapa anterior"));
                continue;
            }
            if !origen.is_file() {
                bail!("No existe el acumulado {} {:04}: {}", acum::nombre_tipo(t), self.numero(t), origen.display());
            }
            let b = fs::read(&origen)?;
            info(format!("{} → {dll}  (SHA-256 {})", origen.display(), &empaquetado::sha256_bytes(&b)[..16]));
            if !self.opciones.dry_run {
                empaquetado::copiar_exacto(&origen, &self.carpeta_trabajo.join(dll))?;
            }
        }
        if self.opciones.dry_run {
            return Ok(Estado::Simulada);
        }
        ok("SQL incorporados como .dll (copia exacta de bytes; no se ejecutó contra ninguna base)");
        Ok(Estado::Hecha)
    }

    fn validar(&mut self) -> Result<Estado> {
        if self.opciones.dry_run {
            info(format!("Se validaría {} (archivos requeridos, versión de Mantis.exe, SQL, sensibles, comparación)", self.carpeta_trabajo.display()));
            return Ok(Estado::Simulada);
        }
        let inf = validacion::validar_paquete(&self.carpeta_trabajo, self.version, self.databases(), self.zip_base.as_deref());
        for a in &inf.advertencias {
            aviso(a);
        }
        if let Some(c) = &inf.comparacion {
            info(format!("Respecto del ZIP anterior: {} modificados, {} nuevos, {} conservados, {} eliminados", c.modificados.len(), c.nuevos.len(), c.conservados.len(), c.eliminados.len()));
            for m in &c.modificados {
                println!("      ~ {m}");
            }
        }
        if !inf.ok() {
            return Err(anyhow!(ValidacionFallida(format!("Validación con errores bloqueantes:\n    - {}", inf.errores.join("\n    - ")))));
        }
        ok("Validación correcta");
        Ok(Estado::Hecha)
    }

    fn zip(&mut self) -> Result<Estado> {
        if self.opciones.dry_run {
            info(format!("Se generaría {} (ZIP plano, primero en una carpeta temporal)", self.zip_final.display()));
            return Ok(Estado::Simulada);
        }
        // Nunca se comprime sin validar justo antes
        let inf = validacion::validar_paquete(&self.carpeta_trabajo, self.version, self.databases(), self.zip_base.as_deref());
        if !inf.ok() {
            return Err(anyhow!(ValidacionFallida(format!("No se genera el ZIP: validación con errores:\n    - {}", inf.errores.join("\n    - ")))));
        }
        let mut reemplazar = false;
        if self.zip_final.exists() {
            // En el menú se pregunta; en consola hace falta --reemplazar
            let permitido = self.opciones.interactivo || self.opciones.reemplazar;
            if !permitido || !self.confirmar(&format!("{} ya existe. ¿Reemplazarlo?", self.zip_final.display()), false)? {
                bail!("{} ya existe: no se sobrescribe sin autorización", self.zip_final.display());
            }
            reemplazar = true;
        }
        let tmp_dir = std::env::temp_dir().join("MantisToolbox");
        fs::create_dir_all(&tmp_dir)?;
        let tmp = tmp_dir.join(format!("{}.tmp", self.version.nombre_zip()));
        let _ = fs::remove_file(&tmp);
        let inicio = Instant::now();
        empaquetado::crear_zip(&self.carpeta_trabajo, &tmp)?;
        let n = empaquetado::probar_zip(&tmp).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        let hash = empaquetado::sha256_archivo(&tmp)?;
        let tam = fs::metadata(&tmp)?.len();
        empaquetado::mover_zip(&tmp, &self.zip_final, reemplazar)?;
        ok(format!("{} ({} archivos, {}, {}s)", self.zip_final.display(), n, crate::archivos::formatear_tamanio(tam), inicio.elapsed().as_secs()));
        info(format!("SHA-256: {hash}"));
        self.generados.push(format!("ZIP: {}  {}  SHA-256 {hash}", self.zip_final.display(), crate::archivos::formatear_tamanio(tam)));
        if !self.plan.contains(&Etapa::Publicar) {
            info("No se publicó en Dropbox: copiá el ZIP a la carpeta de versiones cuando corresponda.");
        }
        Ok(Estado::Hecha)
    }
    /// Pregunta si hacer una acción hacia afuera (Dropbox / SVN). En el menú siempre se pregunta (por
    /// defecto "no"); en consola solo se hace si se pidió expresamente y hay `--si`.
    fn autorizada(&self, pregunta: &str, pedida_en_consola: bool) -> Result<bool> {
        if self.opciones.interactivo {
            return Ok(Confirm::with_theme(&ColorfulTheme::default()).with_prompt(pregunta).default(false).interact()?);
        }
        Ok(pedida_en_consola && self.opciones.si)
    }

    fn publicar(&mut self) -> Result<Estado> {
        let carpeta = Path::new(&self.cfg.versiones_anteriores).to_path_buf();
        let destino = carpeta.join(self.version.nombre_zip());
        info(format!("{} → {}", self.zip_final.display(), destino.display()));
        if self.opciones.dry_run {
            info("Se preguntaría «¿Subir a Dropbox?» (no se copia nada en la simulación).");
            return Ok(Estado::Simulada);
        }
        if !self.zip_final.is_file() {
            bail!("No existe el ZIP {}: generalo antes de subirlo", self.zip_final.display());
        }
        if !self.autorizada(&format!("¿Subir {} a Dropbox ({})?", self.version.nombre_zip(), carpeta.display()), self.opciones.publicar_ok)? {
            return Ok(Estado::Omitida(if self.opciones.interactivo { "el usuario no lo subió".into() } else { "en consola requiere --dropbox y --si".into() }));
        }
        if !carpeta.is_dir() {
            bail!("No existe la carpeta de versiones anteriores {}", carpeta.display());
        }
        let hash_origen = empaquetado::sha256_archivo(&self.zip_final)?;
        if destino.exists() {
            if empaquetado::sha256_archivo(&destino)? == hash_origen {
                ok("Ese ZIP ya está en Dropbox, idéntico");
                return Ok(Estado::Omitida("ya publicado, idéntico".into()));
            }
            if !self.opciones.reemplazar || !self.confirmar(&format!("{} ya existe con otro contenido. ¿Reemplazarlo?", destino.display()), false)? {
                bail!("{} ya existe con otro contenido: no se sobrescribe sin autorización (--reemplazar)", destino.display());
            }
            fs::remove_file(&destino)?;
        }
        let (copiado, _) = crate::archivos::copiar_con_progreso(&self.zip_final, &carpeta)?;
        if empaquetado::sha256_archivo(&copiado)? != hash_origen {
            bail!("La copia en {} no coincide con el ZIP generado (SHA-256 distinto)", copiado.display());
        }
        ok(format!("Subido a {} (SHA-256 verificado); Dropbox lo sincroniza solo", copiado.display()));
        self.generados.push(format!("Dropbox: {}", copiado.display()));
        // Dropbox queda solo con la versión nueva: la anterior pasa a la carpeta local de respaldo (una sola)
        let viejos: Vec<PathBuf> = version::listar_zips(&carpeta)?.into_iter().filter(|z| z.0 < self.version).map(|z| z.1).collect();
        if !viejos.is_empty() {
            let accion = if self.cfg.conservar_anterior { format!("guardar la última en {}", self.cfg.anteriores) } else { "eliminarlos".to_owned() };
            let nombres = viejos.iter().filter_map(|v| v.file_name()).map(|n| n.to_string_lossy().into_owned()).collect::<Vec<_>>().join(", ");
            if self.confirmar(&format!("¿Sacar de Dropbox {nombres} y {accion}?"), true)? {
                for h in empaquetado::archivar_anteriores(&viejos, Path::new(&self.cfg.anteriores), self.cfg.conservar_anterior)? {
                    info(h);
                }
            }
        }
        Ok(Estado::Hecha)
    }

    /// Archivos que lleva el commit: AssemblyInfo.cs y los acumulativos de esta versión.
    fn candidatos_svn(&self) -> Vec<PathBuf> {
        let (d, b, m) = (self.databases(), self.version.build, self.version.minor);
        vec![
            self.assembly_path(),
            acum::ruta_acumulado(d, TipoScript::ContAgro, b),
            acum::ruta_acumulado(d, TipoScript::Comun, m),
            acum::ruta_delta(d, TipoScript::ContAgro, b),
            acum::ruta_delta(d, TipoScript::Comun, m),
        ]
    }

    fn svn(&mut self) -> Result<Estado> {
        let copia = self.solucion().parent().unwrap_or(Path::new(".")).to_path_buf();
        let candidatos = self.candidatos_svn();
        info(format!("Copia de trabajo: {}", copia.display()));
        for c in &candidatos {
            info(format!("  candidato: {}", c.display()));
        }
        let cliente = svn::detectar(&self.cfg.svn);
        info(match &cliente {
            Some(Cliente::Cli(e)) => format!("Cliente SVN: {}", e.display()),
            Some(Cliente::Tortoise(e)) => format!("No hay svn.exe: se usará el diálogo de TortoiseSVN ({})", e.display()),
            None => "No se encontró svn.exe ni TortoiseSVN".to_owned(),
        });
        if self.opciones.dry_run {
            info("Se preguntaría «¿Hacer commit SVN?» y el mensaje; se agregan a SVN los acumulativos sin versionar.");
            return Ok(Estado::Simulada);
        }
        if !copia.join(".svn").is_dir() {
            bail!("{} no es una copia de trabajo de SVN", copia.display());
        }
        let Some(cliente) = cliente else {
            bail!("No se encontró svn.exe ni TortoiseSVN: instalá TortoiseSVN (con las herramientas de línea de comandos) o indicá la ruta en Configuración");
        };
        // AssemblyInfo.cs debe tener la versión que se está publicando
        if !self.satisfecha(Etapa::Version) {
            bail!("AssemblyInfo.cs no tiene la versión {}: no se commitea", self.version);
        }
        let por_defecto = format!("Versión {}.{}.{}", self.version.minor, self.version.build, self.version.revision);
        let mensaje = match (&self.mensaje_svn, self.opciones.interactivo) {
            (Some(m), _) => m.clone(),
            (None, true) => dialoguer::Input::<String>::with_theme(&ColorfulTheme::default()).with_prompt("Mensaje del commit").default(por_defecto).interact_text()?,
            (None, false) => por_defecto,
        };

        match cliente {
            Cliente::Cli(exe) => {
                let mut rutas: Vec<PathBuf> = Vec::new();
                let mut agregar: Vec<PathBuf> = Vec::new(); // archivos a `svn add`; en `rutas` va la carpeta nueva que los contiene
                for c in candidatos.iter().filter(|c| c.is_file()) {
                    match svn::estado(&exe, &copia, c)? {
                        EstadoSvn::SinCambios => info(format!("{} sin cambios: no se incluye", c.display())),
                        EstadoSvn::Modificado => rutas.push(c.clone()),
                        EstadoSvn::SinVersionar => {
                            let raiz = svn::raiz_sin_versionar(&exe, &copia, c)?;
                            agregar.push(c.clone());
                            if !rutas.contains(&raiz) {
                                rutas.push(raiz);
                            }
                        }
                        EstadoSvn::Otro(x) => bail!("{} está en estado SVN '{x}' (¿conflicto?): resolvelo antes", c.display()),
                    }
                }
                if rutas.is_empty() {
                    return Ok(Estado::Omitida("no hay cambios para commitear".into()));
                }
                println!("    Se commitea: ");
                for r in &rutas {
                    println!("      {} {}", if agregar.iter().any(|a| a.starts_with(r)) { "A (nuevo)" } else { "M" }, r.display());
                }
                println!("    Mensaje: {mensaje}");
                if !self.autorizada("¿Hacer commit SVN de estos archivos?", self.opciones.svn_ok)? {
                    return Ok(Estado::Omitida(if self.opciones.interactivo { "el usuario no hizo el commit".into() } else { "en consola requiere --svn y --si".into() }));
                }
                for a in &agregar {
                    svn::agregar(&exe, &copia, a)?;
                }
                let (rev, salida) = svn::commit(&exe, &copia, &rutas, &mensaje)?;
                match rev {
                    Some(r) => ok(format!("Commit SVN realizado: revisión {r}")),
                    None => ok(format!("Commit SVN realizado\n{}", salida.trim())),
                }
                self.generados.push(format!("SVN: {}", rev.map_or("commit realizado".to_owned(), |r| format!("revisión {r}"))));
                Ok(Estado::Hecha)
            }
            Cliente::Tortoise(exe) => {
                if !self.opciones.interactivo {
                    aviso("Sin svn.exe el commit abre el diálogo de TortoiseSVN y espera a que se cierre: por consola no se hace; usá el menú o instalá las herramientas de línea de comandos de TortoiseSVN.");
                    return Ok(Estado::Omitida("por consola requiere svn.exe".into()));
                }
                // Sin `svn status` no se sabe qué está sin versionar: se pasa la carpeta de scripts (versionada) para que
                // el diálogo liste también los archivos nuevos, además de AssemblyInfo.cs
                let mut rutas: Vec<PathBuf> = vec![self.assembly_path()];
                if candidatos.iter().skip(1).any(|c| c.is_file()) {
                    rutas.push(self.databases().to_path_buf());
                }
                if !self.autorizada("¿Abrir el diálogo de commit de TortoiseSVN con estos archivos?", self.opciones.svn_ok)? {
                    return Ok(Estado::Omitida("el usuario no hizo el commit".into()));
                }
                aviso("En el diálogo, tildá solo AssemblyInfo.cs y los archivos de esta versión (el acumulativo nuevo, «sin versionar»); la lista puede traer otros scripts modificados en paralelo: destildalos.");
                svn::commit_tortoise(&exe, &rutas, &mensaje)?;
                aviso("TortoiseSVN se cerró: la herramienta no puede verificar si se hizo el commit; revisalo.");
                Ok(Estado::Hecha)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(dir: &Path) -> Contexto {
        let mut cfg = ConfigWinforms::default();
        cfg.destino = dir.join("dest").display().to_string();
        cfg.build = dir.join("build").display().to_string();
        cfg.databases = dir.join("db").display().to_string();
        cfg.solucion = dir.join("src").join("Mantis.sln").display().to_string();
        Contexto::nuevo(cfg, Version::nueva(59, 2053, 1), None, Opciones { dry_run: true, ..Default::default() })
    }

    #[test]
    fn el_orden_es_fijo_sin_importar_la_seleccion() {
        let t = tempfile::tempdir().unwrap();
        let c = ctx(t.path());
        let (orden, _, _) = c.planificar(&[Etapa::Zip, Etapa::Preparar, Etapa::Compilar, Etapa::Version]);
        assert_eq!(orden, vec![Etapa::Preparar, Etapa::Version, Etapa::Compilar, Etapa::Zip]);
    }

    #[test]
    fn dependencias_no_seleccionadas_se_informan_como_faltantes() {
        let t = tempfile::tempdir().unwrap();
        let c = ctx(t.path());
        let (_, cumplidas, faltantes) = c.planificar(&[Etapa::Binarios]);
        assert!(cumplidas.is_empty());
        assert!(faltantes.contains(&(Etapa::Preparar, Etapa::Binarios)) && faltantes.contains(&(Etapa::Compilar, Etapa::Binarios)));
    }

    #[test]
    fn completo_no_tiene_faltantes() {
        let t = tempfile::tempdir().unwrap();
        let c = ctx(t.path());
        let (orden, _, faltantes) = c.planificar(&etapas_completo());
        assert_eq!(orden.len(), 11);
        assert!(faltantes.is_empty());
    }

    #[test]
    fn claves_de_pasos_y_alias() {
        assert_eq!(Etapa::desde_clave("sql-contagro"), Some(Etapa::AcumContAgro));
        assert_eq!(Etapa::desde_clave("EMPAQUETAR"), Some(Etapa::Zip));
        assert_eq!(Etapa::desde_clave("nada"), None);
        for e in Etapa::TODAS {
            assert_eq!(Etapa::desde_clave(e.clave()), Some(e));
        }
    }


    fn pe_falso(v: Version, relleno: u8) -> Vec<u8> {
        let mut b = vec![relleno; 16];
        b.extend_from_slice(&0xFEEF04BDu32.to_le_bytes());
        b.extend_from_slice(&0x0001_0000u32.to_le_bytes());
        b.extend_from_slice(&((v.major << 16) | v.minor).to_le_bytes());
        b.extend_from_slice(&((v.build << 16) | v.revision).to_le_bytes());
        b
    }

    fn delta_sql(n: u32) -> Vec<u8> {
        format!("if exists (select 1)
drop procedure [dbo].[AlterTable_{n:04}]
GO

CREATE PROCEDURE [AlterTable_{n:04}]
AS
SELECT 1
GO

exec AlterTable_{n:04}
").into_bytes()
    }

    /// Recorre Preparar → acumulados → Binarios → Scripts → Validar → Zip con archivos de prueba.
    #[test]
    fn flujo_de_empaquetado_de_punta_a_punta() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let t = tempfile::tempdir().unwrap();
        let (db, build) = (t.path().join("db"), t.path().join("build"));
        let (anterior, nuevo) = (Version::nueva(59, 2052, 1), Version::nueva(59, 2053, 1));
        // Bases: ContAgro 2052 acumulado + delta 2053; Comun 0059 acumulado ya existente
        let mut acc2052 = vec![0xEF, 0xBB, 0xBF];
        acc2052.extend_from_slice(&delta_sql(2052));
        acc2052.extend_from_slice(b"
exec sp_UpdateStatistics");
        let a = acum::ruta_acumulado(&db, TipoScript::ContAgro, 2052);
        fs::create_dir_all(a.parent().unwrap()).unwrap();
        fs::write(&a, &acc2052).unwrap();
        let d = acum::ruta_delta(&db, TipoScript::ContAgro, 2053);
        fs::create_dir_all(d.parent().unwrap()).unwrap();
        fs::write(&d, delta_sql(2053)).unwrap();
        let comun = delta_sql(59);
        let c = acum::ruta_acumulado(&db, TipoScript::Comun, 59);
        fs::create_dir_all(c.parent().unwrap()).unwrap();
        fs::write(&c, &comun).unwrap();
        // procedencia: lo que dejan el PostBuild (obj\Release) y MantisPdfGen
        let pdf = t.path().join("src/MantisPdfGen/MantisPdfGen/MantisPdfGen/bin/Release");
        let rel = t.path().join("src/Mantis/obj/Release");
        fs::create_dir_all(&pdf).unwrap();
        fs::create_dir_all(&rel).unwrap();
        fs::write(pdf.join("MantisPdfGen.exe"), b"nuevo MantisPdfGen.exe").unwrap();
        fs::write(rel.join("Mantis.exe"), pe_falso(nuevo, 1)).unwrap();
        // build con los 12 binarios de la versión nueva; ZIP anterior con la versión vieja y un archivo externo
        fs::create_dir_all(&build).unwrap();
        for n in BINARIOS {
            fs::write(build.join(n), if n == "Mantis.exe" { pe_falso(nuevo, 1) } else { format!("nuevo {n}").into_bytes() }).unwrap();
        }
        let zip_base = t.path().join("Version 59.2052.1.zip");
        let mut zw = zip::ZipWriter::new(fs::File::create(&zip_base).unwrap());
        let mut entradas: Vec<(String, Vec<u8>)> = BINARIOS.iter().map(|n| (n.to_string(), if *n == "Mantis.exe" { pe_falso(anterior, 1) } else { format!("viejo {n}").into_bytes() })).collect();
        entradas.push(("NHibernate.dll".into(), b"externa".to_vec()));
        entradas.push((SQL_CONTAGRO_DLL.into(), acc2052.clone()));
        entradas.push((SQL_COMUN_DLL.into(), comun.clone()));
        for (n, b) in &entradas {
            zw.start_file(n.as_str(), SimpleFileOptions::default()).unwrap();
            zw.write_all(b).unwrap();
        }
        zw.finish().unwrap();

        let mut cfg = ConfigWinforms::default();
        cfg.destino = t.path().join("dest").display().to_string();
        cfg.build = build.display().to_string();
        cfg.databases = db.display().to_string();
        cfg.solucion = t.path().join("src").join("Mantis.sln").display().to_string();
        let mut ctx = Contexto::nuevo(cfg, nuevo, Some(zip_base.clone()), Opciones { si: true, ..Default::default() });
        let r = ctx.ejecutar(vec![Etapa::Zip, Etapa::Preparar, Etapa::AcumContAgro, Etapa::AcumComun, Etapa::Binarios, Etapa::Scripts, Etapa::Validar]);
        assert_eq!(r, SALIDA_OK, "{:?}", ctx.resultados);
        assert!(ctx.zip_final.is_file());
        // El acumulado generado se guardó en MantisNet.Databases y viaja como Actualizacion.dll
        let generado = fs::read(acum::ruta_acumulado(&db, TipoScript::ContAgro, 2053)).unwrap();
        let hashes = empaquetado::hashes_zip(&ctx.zip_final).unwrap();
        assert_eq!(hashes[SQL_CONTAGRO_DLL], empaquetado::sha256_bytes(&generado));
        assert_eq!(hashes["NHibernate.dll"], empaquetado::sha256_bytes(b"externa")); // lo no compilado se conserva
        assert_ne!(hashes["Mantis.exe"], empaquetado::hashes_zip(&zip_base).unwrap()["Mantis.exe"]);
        assert_eq!(hashes.len(), 15);
        // Una segunda corrida no pisa el ZIP existente
        let mut otra = Contexto::nuevo(ctx.cfg.clone(), nuevo, Some(zip_base), Opciones { si: true, ..Default::default() });
        assert_ne!(otra.ejecutar(vec![Etapa::Zip]), SALIDA_OK);
    }


    #[test]
    fn subir_a_dropbox_solo_si_se_pide_y_no_pisa() {
        let t = tempfile::tempdir().unwrap();
        let drop = t.path().join("dropbox");
        fs::create_dir_all(&drop).unwrap();
        let mut cfg = ConfigWinforms::default();
        cfg.destino = t.path().join("dest").display().to_string();
        cfg.versiones_anteriores = drop.display().to_string();
        let v = Version::nueva(59, 2053, 1);
        fs::create_dir_all(&cfg.destino).unwrap();
        fs::write(Path::new(&cfg.destino).join(v.nombre_zip()), b"zip de prueba").unwrap();
        let publicado = drop.join(v.nombre_zip());
        // Consola sin --dropbox: se omite, no copia nada
        let mut c = Contexto::nuevo(cfg.clone(), v, None, Opciones { si: true, ..Default::default() });
        assert_eq!(c.ejecutar(vec![Etapa::Publicar]), SALIDA_OK);
        assert!(!publicado.exists());
        // Con --dropbox y --si: copia y verifica
        let o = Opciones { si: true, publicar_ok: true, ..Default::default() };
        let mut c = Contexto::nuevo(cfg.clone(), v, None, o);
        assert_eq!(c.ejecutar(vec![Etapa::Publicar]), SALIDA_OK);
        assert_eq!(fs::read(&publicado).unwrap(), b"zip de prueba");
        // Otro contenido ya publicado: no se pisa sin --reemplazar
        fs::write(&publicado, b"otro").unwrap();
        let mut c = Contexto::nuevo(cfg, v, None, o);
        assert_ne!(c.ejecutar(vec![Etapa::Publicar]), SALIDA_OK);
        assert_eq!(fs::read(&publicado).unwrap(), b"otro");
    }

    #[test]
    fn la_propuesta_mira_dropbox_y_no_la_carpeta_local() {
        let t = tempfile::tempdir().unwrap();
        let (drop, local, db) = (t.path().join("drop"), t.path().join("local"), t.path().join("db"));
        for d in [&drop, &local, &db] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(drop.join("Version 59.2052.1.zip"), b"x").unwrap();
        fs::write(local.join("Version 59.2053.1.zip"), b"x").unwrap(); // borrador local: no debe influir
        let mut cfg = ConfigWinforms::default();
        cfg.versiones_anteriores = drop.display().to_string();
        cfg.destino = local.display().to_string();
        cfg.databases = db.display().to_string();
        cfg.solucion = t.path().join("Mantis.sln").display().to_string();
        let s = sugerir(&cfg).unwrap();
        assert_eq!(s.zip_base.unwrap().0, Version::nueva(59, 2052, 1));
        assert_eq!(s.propuesta, Version::nueva(59, 2052, 2));
    }

    #[test]
    fn dependencias_transitivas_se_incorporan() {
        let t = tempfile::tempdir().unwrap();
        let c = ctx(t.path());
        // Zip → Validar → Binarios → Compilar → Version: todas faltan, no solo la directa
        let (_, _, faltantes) = c.planificar(&[Etapa::Zip]);
        for e in [Etapa::Validar, Etapa::Binarios, Etapa::Scripts, Etapa::Compilar, Etapa::Version, Etapa::Preparar] {
            assert!(faltantes.iter().any(|(d, _)| *d == e), "falta {e:?}");
        }
    }

    #[test]
    fn reemplazar_no_regenera_acumulados_que_la_version_no_cambia() {
        let t = tempfile::tempdir().unwrap();
        let db = t.path().join("db");
        let mut acc = vec![0xEF, 0xBB, 0xBF];
        acc.extend_from_slice(&delta_sql(2052));
        acc.extend_from_slice(b"\r\n\r\nexec sp_UpdateStatistics");
        let a = acum::ruta_acumulado(&db, TipoScript::ContAgro, 2052);
        fs::create_dir_all(a.parent().unwrap()).unwrap();
        fs::write(&a, &acc).unwrap();
        let mut cfg = ConfigWinforms::default();
        cfg.databases = db.display().to_string();
        let zip_base = t.path().join("Version 59.2052.1.zip");
        let o = Opciones { si: true, reemplazar: true, ..Default::default() };
        let mut c = Contexto::nuevo(cfg, Version::nueva(59, 2052, 2), Some(zip_base), o);
        assert!(matches!(c.acumulado(TipoScript::ContAgro).unwrap(), Estado::Omitida(_)));
        assert_eq!(fs::read(&a).unwrap(), acc);
    }

    #[test]
    fn dry_run_no_modifica_nada() {
        let t = tempfile::tempdir().unwrap();
        let mut c = ctx(t.path());
        let r = c.ejecutar(vec![Etapa::Version, Etapa::Preparar]);
        // Sin ZIP base ni AssemblyInfo falla, pero sin escribir en disco
        assert_ne!(r, SALIDA_OK);
        assert!(!t.path().join("dest").exists());
    }
}
