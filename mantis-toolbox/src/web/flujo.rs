//! Flujo del armado de una versión de Mantis Web: etapas en orden fijo, dry-run, rollback y ejecución.
//!
//! Etapas: preparar → restaurar → versionado → publicar → validar → zip → dropbox → svn.
//! Dropbox y SVN solo se hacen con confirmación expresa (menú) o `--dropbox`/`--svn` + `--si` (consola).

use std::fs::{self, File};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use chrono::Local;
use console::style;
use dialoguer::{theme::ColorfulTheme, Confirm};
use indicatif::ProgressBar;

use crate::actualizar::TipoScript;
use crate::config::ConfigWeb;
use crate::web::{proyecto, validacion};
use crate::winforms::acumulativo as acum;
use crate::winforms::empaquetado;
use crate::winforms::flujo::{Estado, Opciones, ValidacionFallida, SALIDA_FALLA, SALIDA_OK, SALIDA_USO, SALIDA_VALIDACION};
use crate::winforms::svn::{self, Cliente, Estado as EstadoSvn};
use crate::winforms::version::Version;
use crate::{aviso, info, ok, titulo};

/// Versión mayor del SDK de .NET con la que se compila MantisWeb.
const DOTNET_MAYOR: u32 = 9;

/// Versión del SDK de .NET 9 más alta instalada (`dotnet --list-sdks`).
fn sdk_dotnet_9() -> Result<String> {
    let o = Command::new("dotnet").arg("--list-sdks").output().context("No se pudo ejecutar dotnet (¿está en el PATH?)")?;
    elegir_sdk(&String::from_utf8_lossy(&o.stdout), DOTNET_MAYOR)
}

fn elegir_sdk(listado: &str, mayor: u32) -> Result<String> {
    let clave = |v: &str| -> Vec<u32> { v.split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok()).collect() };
    listado
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|v| !v.contains('-') && clave(v).first() == Some(&mayor))
        .max_by_key(|v| clave(v))
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("No hay un SDK de .NET {mayor} instalado (dotnet --list-sdks): instalalo para poder publicar MantisWeb"))
}

/// Archivo de Dropbox "solo en línea": leerlo lo descarga entero.
fn solo_en_la_nube(ruta: &Path) -> bool {
    // FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    fs::metadata(ruta).is_ok_and(|m| m.file_attributes() & (0x1000 | 0x0040_0000) != 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Etapa {
    Preparar,
    Restaurar,
    Version,
    Publicar,
    Validar,
    Zip,
    Dropbox,
    Svn,
}

impl Etapa {
    pub const TODAS: [Etapa; 8] = [Etapa::Preparar, Etapa::Restaurar, Etapa::Version, Etapa::Publicar, Etapa::Validar, Etapa::Zip, Etapa::Dropbox, Etapa::Svn];

    pub fn nombre(self) -> &'static str {
        match self {
            Etapa::Preparar => "Verificar herramientas y copia de trabajo",
            Etapa::Restaurar => "Restaurar paquetes (dotnet restore / npm)",
            Etapa::Version => "Actualizar <Version> del csproj",
            Etapa::Publicar => "Publicar (dotnet publish -c Release)",
            Etapa::Validar => "Validar versión",
            Etapa::Zip => "Generar ZIP",
            Etapa::Dropbox => "Subir a Dropbox",
            Etapa::Svn => "Commit SVN del csproj",
        }
    }

    pub fn clave(self) -> &'static str {
        match self {
            Etapa::Preparar => "preparar",
            Etapa::Restaurar => "restaurar",
            Etapa::Version => "versionado",
            Etapa::Publicar => "publicar",
            Etapa::Validar => "validar",
            Etapa::Zip => "zip",
            Etapa::Dropbox => "dropbox",
            Etapa::Svn => "svn",
        }
    }

    pub fn desde_clave(s: &str) -> Option<Etapa> {
        Etapa::TODAS.into_iter().find(|e| e.clave() == s.trim().to_ascii_lowercase()).or(match s.trim().to_ascii_lowercase().as_str() {
            "version" => Some(Etapa::Version),
            "empaquetar" => Some(Etapa::Zip),
            "commit" => Some(Etapa::Svn),
            _ => None,
        })
    }
}

pub fn etapas_completo() -> Vec<Etapa> {
    Etapa::TODAS.to_vec()
}

/// Todo hasta el ZIP (sin Dropbox ni SVN).
pub fn etapas_zip() -> Vec<Etapa> {
    Etapa::TODAS.into_iter().filter(|e| *e <= Etapa::Zip).collect()
}

// ── Detección y sugerencia de versión ────────────────────────────────────────

#[derive(Debug)]
pub struct Sugerencia {
    pub zips: Vec<(Version, PathBuf)>,
    pub ultimo_comun: Option<u32>,
    pub ultimo_contagro: Option<u32>,
    pub acumulado_comun: Option<u32>,
    pub acumulado_contagro: Option<u32>,
    /// Con los números de los acumulativos ya armados (lo seguro).
    pub propuesta: Version,
    /// Si hay un incremental posterior al último acumulativo (Win todavía no lo armó): la versión que lo incluiría.
    pub alternativa: Option<Version>,
    pub avisos: Vec<String>,
}

/// Las versiones publicadas son las de la carpeta de Dropbox de Web; la Revisión es independiente de la de Win.
pub fn sugerir(cfg: &ConfigWeb) -> Result<Sugerencia> {
    let databases = Path::new(&cfg.databases);
    let zips = proyecto::listar_zips(Path::new(&cfg.dropbox)).unwrap_or_default();
    let (ultimo_comun, ultimo_contagro) = (acum::ultimo_delta(databases, TipoScript::Comun)?, acum::ultimo_delta(databases, TipoScript::ContAgro)?);
    let acumulado_comun = acum::acumulado_previo(databases, TipoScript::Comun, u32::MAX)?;
    let acumulado_contagro = acum::acumulado_previo(databases, TipoScript::ContAgro, u32::MAX)?;
    let (zm, zb) = zips.last().map_or((0, 0), |z| (z.0.minor, z.0.build));
    let revision = |m: u32, b: u32| zips.iter().filter(|z| z.0.minor == m && z.0.build == b).map(|z| z.0.revision).max().map_or(1, |r| r + 1);

    let (ma, ba) = (acumulado_comun.unwrap_or(0).max(zm), acumulado_contagro.unwrap_or(0).max(zb));
    let (mi, bi) = (ultimo_comun.unwrap_or(0).max(ma), ultimo_contagro.unwrap_or(0).max(ba));
    let propuesta = Version::nueva(ma, ba, revision(ma, ba));
    let alternativa = ((mi, bi) != (ma, ba)).then(|| Version::nueva(mi, bi, revision(mi, bi)));

    let mut avisos = Vec::new();
    match zips.last() {
        None => avisos.push("No se encontró ningún ZIP de Mantis Web en Dropbox.".to_owned()),
        Some((z, _)) if (z.minor, z.build) == (propuesta.minor, propuesta.build) => {
            avisos.push(format!("Sub-versión de {z}: solo sube la Revisión (las subversiones de Web son independientes de las de Win)."));
        }
        _ => {}
    }
    if let Some(a) = alternativa {
        avisos.push(format!(
            "Hay un incremental sin acumulativo (Comun {}, ContAgro {}): Win todavía no armó esa versión. Podés armar {a} igual, o la sub-versión {propuesta}.",
            ultimo_comun.map_or("-".into(), |n| n.to_string()),
            ultimo_contagro.map_or("-".into(), |n| n.to_string())
        ));
    }
    Ok(Sugerencia { zips, ultimo_comun, ultimo_contagro, acumulado_comun, acumulado_contagro, propuesta, alternativa, avisos })
}

// ── Contexto ────────────────────────────────────────────────────────────────

pub struct Contexto {
    pub cfg: ConfigWeb,
    pub version: Version,
    pub opciones: Opciones,
    pub carpeta_trabajo: PathBuf,
    pub zip_final: PathBuf,
    csproj_original: Option<Vec<u8>>,
    plan: Vec<Etapa>,
    resultados: Vec<(Etapa, String, Duration)>,
    generados: Vec<String>,
    pub mensaje_svn: Option<String>,
}

impl Contexto {
    pub fn nuevo(cfg: ConfigWeb, version: Version, opciones: Opciones) -> Contexto {
        let carpeta_trabajo = Path::new(&cfg.destino).join(proyecto::nombre_carpeta(version));
        let zip_final = Path::new(&cfg.destino).join(proyecto::nombre_zip(version));
        Contexto { cfg, version, opciones, carpeta_trabajo, zip_final, csproj_original: None, plan: Vec::new(), resultados: Vec::new(), generados: Vec::new(), mensaje_svn: None }
    }

    fn csproj(&self) -> &Path {
        Path::new(&self.cfg.proyecto)
    }

    /// Carpeta de la solución web (contiene también MantisWeb.Client, Shared, etc.).
    fn raiz(&self) -> PathBuf {
        self.csproj().parent().and_then(Path::parent).unwrap_or(Path::new(".")).to_path_buf()
    }

    /// Carpeta desde la que se invoca `dotnet` para forzar el SDK 9, aunque haya uno más nuevo instalado.
    /// El muxer elige el SDK según el `global.json` del directorio actual, y el repo no trae uno:
    /// se escribe uno temporal con la versión exacta del SDK 9 más alto y se usa como cwd.
    fn dir_dotnet(&self) -> Result<PathBuf> {
        let sdk = sdk_dotnet_9()?;
        let dir = std::env::temp_dir().join("MantisToolbox").join("sdk-dotnet-9");
        fs::create_dir_all(&dir)?;
        let json = format!("{{\n  \"sdk\": {{\n    \"version\": \"{sdk}\",\n    \"rollForward\": \"disable\"\n  }}\n}}\n");
        fs::write(dir.join("global.json"), json).with_context(|| format!("No se pudo escribir el global.json en {}", dir.display()))?;
        Ok(dir)
    }

    fn confirmar(&self, pregunta: &str, defecto: bool) -> Result<bool> {
        if self.opciones.dry_run || (self.opciones.si && !self.opciones.interactivo) {
            return Ok(true);
        }
        if self.opciones.interactivo {
            return Ok(Confirm::with_theme(&ColorfulTheme::default()).with_prompt(pregunta).default(defecto).interact()?);
        }
        bail!("{pregunta} — requiere confirmación (usá --si)")
    }

    /// Acciones hacia afuera (Dropbox / SVN): en el menú se pregunta (por defecto no); en consola, solo con el flag y `--si`.
    fn autorizada(&self, pregunta: &str, pedida_en_consola: bool) -> Result<bool> {
        if self.opciones.interactivo {
            return Ok(Confirm::with_theme(&ColorfulTheme::default()).with_prompt(pregunta).default(false).interact()?);
        }
        Ok(pedida_en_consola && self.opciones.si)
    }

    fn zip_anterior(&self) -> Option<PathBuf> {
        proyecto::listar_zips(Path::new(&self.cfg.dropbox)).ok()?.into_iter().rev().find(|z| z.0 < self.version).map(|z| z.1)
    }

    /// El anterior que se puede leer sin descargar nada: la copia local de respaldo o el de Dropbox si ya está bajado.
    fn zip_para_comparar(&self) -> Option<PathBuf> {
        let z = self.zip_anterior()?;
        let local = Path::new(&self.cfg.anteriores).join(z.file_name()?);
        if local.is_file() {
            return Some(local);
        }
        if solo_en_la_nube(&z) {
            info(format!("{} está solo en la nube: se omite la comparación para no descargarlo", z.display()));
            return None;
        }
        Some(z)
    }

    fn version_del_csproj(&self) -> Option<Version> {
        fs::read(self.csproj()).ok().and_then(|b| proyecto::leer_version(&b).ok())
    }

    pub fn ejecutar(&mut self, seleccion: Vec<Etapa>) -> i32 {
        let t0 = Instant::now();
        let orden: Vec<Etapa> = Etapa::TODAS.into_iter().filter(|e| seleccion.contains(e)).collect();
        if orden.is_empty() {
            aviso("No hay etapas seleccionadas.");
            return SALIDA_USO;
        }
        titulo(&format!("Mantis Web {} {}", self.version, if self.opciones.dry_run { "(simulación: no se modifica nada)" } else { "" }));
        info(format!("Paquete: {}", self.zip_final.display()));
        info(format!("Etapas: {}", orden.iter().map(|e| e.clave()).collect::<Vec<_>>().join(" → ")));
        self.plan = orden.clone();
        if !self.opciones.dry_run {
            match self.confirmar(&format!("¿Armar Mantis Web {} con estas etapas?", self.version), true) {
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
                        Estado::Simulada => "simulada".to_owned(),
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
        if self.resultados.last().map_or(false, |(e, r, _)| r == "FALLÓ" && *e <= Etapa::Zip) {
            self.restaurar_csproj();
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
        if codigo == SALIDA_OK && !self.opciones.dry_run && self.csproj_original.is_some() && !commiteado {
            info("MantisWeb.csproj quedó modificado (no se hizo commit): revisalo y commitealo cuando corresponda.");
        }
    }

    fn restaurar_csproj(&mut self) {
        if let Some(orig) = self.csproj_original.take() {
            match fs::write(self.csproj(), orig) {
                Ok(()) => info("MantisWeb.csproj restaurado a su contenido original."),
                Err(e) => aviso(format!("No se pudo restaurar MantisWeb.csproj: {e}")),
            }
        }
    }

    fn ejecutar_etapa(&mut self, e: Etapa) -> Result<Estado> {
        match e {
            Etapa::Preparar => self.preparar(),
            Etapa::Restaurar => self.restaurar(),
            Etapa::Version => self.actualizar_version(),
            Etapa::Publicar => self.publicar(),
            Etapa::Validar => self.validar(),
            Etapa::Zip => self.zip(),
            Etapa::Dropbox => self.dropbox(),
            Etapa::Svn => self.svn(),
        }
    }

    /// Corre un programa con la salida en un log (con un indicador de actividad). Falla si el código no es 0.
    fn correr(&self, exe: &str, args: &[String], dir: &Path, log: &Path, mensaje: &str) -> Result<()> {
        if let Some(d) = log.parent() {
            fs::create_dir_all(d)?;
        }
        let f = File::create(log).with_context(|| format!("No se pudo crear {}", log.display()))?;
        let f2 = f.try_clone()?;
        let mut hijo = Command::new(exe)
            .args(args)
            .current_dir(dir)
            .stdout(Stdio::from(f))
            .stderr(Stdio::from(f2))
            .spawn()
            .with_context(|| format!("No se pudo ejecutar {exe}"))?;
        let pb = ProgressBar::new_spinner();
        pb.set_message(mensaje.to_owned());
        pb.enable_steady_tick(Duration::from_millis(120));
        let estado = hijo.wait()?;
        pb.finish_and_clear();
        if !estado.success() {
            let texto = String::from_utf8_lossy(&fs::read(log).unwrap_or_default()).into_owned();
            let errores: Vec<&str> = texto.lines().filter(|l| l.to_ascii_lowercase().contains("error")).take(12).collect();
            bail!("{exe} {} falló (código {:?}). Log: {}\n  {}", args.first().map_or("", String::as_str), estado.code(), log.display(), errores.join("\n  "));
        }
        Ok(())
    }

    fn log(&self, nombre: &str) -> PathBuf {
        Path::new(&self.cfg.destino).join("logs").join(format!("{nombre}_{}.log", Local::now().format("%Y%m%d_%H%M%S")))
    }

    // ── Etapas ────────────────────────────────────────────────────────────

    fn preparar(&mut self) -> Result<Estado> {
        let mut problemas = Vec::new();
        if !self.csproj().is_file() {
            problemas.push(format!("No existe {}", self.csproj().display()));
        }
        match sdk_dotnet_9() {
            Ok(v) => info(format!("dotnet SDK {v} (se fuerza la versión {DOTNET_MAYOR}.x)")),
            Err(e) => problemas.push(e.to_string()),
        }
        for (exe, nombre) in [("node", "node"), ("npm.cmd", "npm")] {
            match Command::new(exe).arg("--version").output() {
                Ok(o) if o.status.success() => info(format!("{nombre} {}", String::from_utf8_lossy(&o.stdout).trim())),
                _ => problemas.push(format!("No se encontró {nombre} (¿está en el PATH?)")),
            }
        }
        // Se publica lo que hay en disco: avisar si la copia de trabajo tiene cambios sin commitear
        if let Some(Cliente::Cli(exe)) = svn::detectar(&self.cfg.svn) {
            match svn::cambios_locales(&exe, &self.raiz()) {
                Ok(c) if !c.is_empty() => {
                    aviso(format!("Hay {} archivos modificados sin commitear en {} (se publica lo que hay en disco):", c.len(), self.raiz().display()));
                    for l in c.iter().take(6) {
                        println!("      {l}");
                    }
                }
                Ok(_) => ok("La copia de trabajo no tiene cambios sin commitear"),
                Err(e) => aviso(format!("No se pudo consultar el estado de SVN: {e}")),
            }
        }
        if !problemas.is_empty() {
            if self.opciones.dry_run {
                problemas.iter().for_each(|p| aviso(p));
                return Ok(Estado::Simulada);
            }
            bail!("{}", problemas.join("\n  "));
        }
        Ok(if self.opciones.dry_run { Estado::Simulada } else { Estado::Hecha })
    }

    fn restaurar(&mut self) -> Result<Estado> {
        let vue = self.csproj().parent().unwrap_or(Path::new(".")).join("VueClientApp");
        let lock = vue.join("package-lock.json");
        let instalado = vue.join("node_modules").join(".package-lock.json");
        // Lo mínimo necesario: npm ci solo si falta node_modules o el package-lock cambió desde la última instalación
        let al_dia = match (fs::metadata(&lock).and_then(|m| m.modified()), fs::metadata(&instalado).and_then(|m| m.modified())) {
            (Ok(l), Ok(i)) => i >= l,
            _ => false,
        };
        info(format!("dotnet restore {}", self.csproj().display()));
        info(if al_dia { "npm: node_modules está al día, no se reinstala".to_owned() } else { format!("npm ci en {}", vue.display()) });
        if self.opciones.dry_run {
            return Ok(Estado::Simulada);
        }
        let dir = self.dir_dotnet()?;
        self.correr("dotnet", &["restore".into(), self.cfg.proyecto.clone()], &dir, &self.log("restore"), "dotnet restore…")?;
        if !al_dia {
            self.correr("npm.cmd", &["ci".into()], &vue, &self.log("npm_ci"), "npm ci…")?;
        }
        ok("Paquetes restaurados");
        Ok(Estado::Hecha)
    }

    fn actualizar_version(&mut self) -> Result<Estado> {
        let ruta = self.csproj().to_path_buf();
        let original = fs::read(&ruta).with_context(|| format!("No se pudo leer {}", ruta.display()))?;
        let actual = proyecto::leer_version(&original)?;
        if actual == self.version {
            return Ok(Estado::Omitida(format!("el csproj ya tiene {actual}")));
        }
        let nuevo = proyecto::aplicar_version(&original, self.version)?;
        info(ruta.display().to_string());
        println!("    <Version>: {} → {}", style(actual).red(), style(self.version).green());
        if self.opciones.dry_run {
            return Ok(Estado::Simulada);
        }
        if !self.confirmar("¿Modificar MantisWeb.csproj?", true)? {
            bail!("Cancelado por el usuario: el csproj no se modificó");
        }
        let respaldo = std::env::temp_dir().join("MantisToolbox");
        fs::create_dir_all(&respaldo)?;
        let copia = respaldo.join(format!("MantisWeb.csproj.{}.bak", Local::now().format("%Y%m%d_%H%M%S")));
        fs::write(&copia, &original).with_context(|| format!("No se pudo guardar el respaldo {}", copia.display()))?;
        info(format!("Respaldo: {}", copia.display()));
        fs::write(&ruta, &nuevo).with_context(|| format!("No se pudo escribir {}", ruta.display()))?;
        self.csproj_original = Some(original);
        ok("MantisWeb.csproj actualizado");
        Ok(Estado::Hecha)
    }

    fn publicar(&mut self) -> Result<Estado> {
        let args: Vec<String> = ["publish".to_owned(), self.cfg.proyecto.clone(), "-c".into(), "Release".into(), "-o".into(), self.carpeta_trabajo.display().to_string(), "-nologo".into(), "-v:minimal".into()].to_vec();
        info(format!("dotnet {}", args.join(" ")));
        if self.opciones.dry_run {
            return Ok(Estado::Simulada);
        }
        if self.version_del_csproj() != Some(self.version) {
            bail!("MantisWeb.csproj no tiene la versión {}: publicar ahora generaría otra versión", self.version);
        }
        if fs::read_dir(&self.carpeta_trabajo).map_or(false, |mut d| d.next().is_some()) {
            let hay_permiso = self.opciones.interactivo || self.opciones.reemplazar;
            if !hay_permiso || !self.confirmar(&format!("{} ya existe. ¿Borrarla y volver a publicar?", self.carpeta_trabajo.display()), true)? {
                bail!("{} ya existe: no se pisa sin autorización (--reemplazar)", self.carpeta_trabajo.display());
            }
            fs::remove_dir_all(&self.carpeta_trabajo).with_context(|| format!("No se pudo borrar {}", self.carpeta_trabajo.display()))?;
        }
        // Vue antes del publish: MSBuild lista wwwroot al arrancar y, si el csproj recompila Vue a mitad de camino,
        // cambian los nombres con hash y falla la compresión ("The asset ... can not be found").
        let vue = self.csproj().parent().unwrap_or(Path::new(".")).join("VueClientApp");
        if vue.join("package.json").is_file() {
            self.correr("npm.cmd", &["run".into(), "build:copy".into()], &vue, &self.log("vue"), "npm run build:copy…")?;
        }
        let log = self.log("publish");
        let dir = self.dir_dotnet()?;
        let t = Instant::now();
        self.correr("dotnet", &args, &dir, &log, "dotnet publish (compila Vue, FormatMigrator y descarga Chromium)…")?;
        ok(format!("Publicado en {} ({})", self.carpeta_trabajo.display(), crate::humano(t.elapsed().as_secs())));
        info(format!("Log: {}", log.display()));
        self.generados.push(format!("Log de publicación: {}", log.display()));
        Ok(Estado::Hecha)
    }

    fn validar(&mut self) -> Result<Estado> {
        if self.opciones.dry_run {
            info(format!("Se validaría {} (archivos requeridos, versión de MantisWeb.dll, prohibidos, comparación)", self.carpeta_trabajo.display()));
            return Ok(Estado::Simulada);
        }
        let anterior = self.zip_para_comparar();
        let inf = validacion::validar_paquete(&self.carpeta_trabajo, self.version, anterior.as_deref());
        for a in &inf.advertencias {
            aviso(a);
        }
        if !inf.ok() {
            return Err(anyhow!(ValidacionFallida(format!("Validación con errores bloqueantes:\n    - {}", inf.errores.join("\n    - ")))));
        }
        ok("Validación correcta");
        Ok(Estado::Hecha)
    }

    fn zip(&mut self) -> Result<Estado> {
        if self.opciones.dry_run {
            info(format!("Se generaría {} (deflate nivel {}, sin recomprimir .gz/.br/.png…)", self.zip_final.display(), self.cfg.nivel_zip));
            return Ok(Estado::Simulada);
        }
        if !self.carpeta_trabajo.is_dir() {
            bail!("No existe {}: publicá antes (etapa publicar)", self.carpeta_trabajo.display());
        }
        let inf = validacion::validar_paquete(&self.carpeta_trabajo, self.version, None);
        if !inf.ok() {
            return Err(anyhow!(ValidacionFallida(format!("No se genera el ZIP: validación con errores:\n    - {}", inf.errores.join("\n    - ")))));
        }
        let mut reemplazar = false;
        if self.zip_final.exists() {
            if !(self.opciones.interactivo || self.opciones.reemplazar) || !self.confirmar(&format!("{} ya existe. ¿Reemplazarlo?", self.zip_final.display()), false)? {
                bail!("{} ya existe: no se sobrescribe sin autorización (--reemplazar)", self.zip_final.display());
            }
            reemplazar = true;
        }
        let tmp = Path::new(&self.cfg.destino).join(format!("{}.parcial", proyecto::nombre_zip(self.version)));
        let _ = fs::remove_file(&tmp);
        let inicio = Instant::now();
        let archivos = proyecto::crear_zip(&self.carpeta_trabajo, &tmp, self.cfg.nivel_zip).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        empaquetado::probar_zip(&tmp).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        let hash = empaquetado::sha256_archivo(&tmp)?;
        let tam = fs::metadata(&tmp)?.len();
        empaquetado::mover_zip(&tmp, &self.zip_final, reemplazar)?;
        ok(format!("{} ({} archivos, {}, {})", self.zip_final.display(), archivos, crate::archivos::formatear_tamanio(tam), crate::humano(inicio.elapsed().as_secs())));
        info(format!("SHA-256: {hash}"));
        self.generados.push(format!("ZIP: {}  {}  SHA-256 {hash}", self.zip_final.display(), crate::archivos::formatear_tamanio(tam)));
        if !self.plan.contains(&Etapa::Dropbox) {
            info("No se publicó en Dropbox: copiá el ZIP a la carpeta de Mantis Web cuando corresponda.");
        }
        Ok(Estado::Hecha)
    }

    fn dropbox(&mut self) -> Result<Estado> {
        let carpeta = PathBuf::from(&self.cfg.dropbox);
        let destino = carpeta.join(proyecto::nombre_zip(self.version));
        info(format!("{} → {}", self.zip_final.display(), destino.display()));
        if self.opciones.dry_run {
            info("Se preguntaría «¿Subir a Dropbox?»; luego la versión anterior pasaría a la carpeta de respaldo (una sola).");
            return Ok(Estado::Simulada);
        }
        if !self.zip_final.is_file() {
            bail!("No existe el ZIP {}: generalo antes de subirlo", self.zip_final.display());
        }
        if !self.autorizada(&format!("¿Subir {} a Dropbox ({})?", proyecto::nombre_zip(self.version), carpeta.display()), self.opciones.publicar_ok)? {
            return Ok(Estado::Omitida(if self.opciones.interactivo { "el usuario no lo subió".into() } else { "en consola requiere --dropbox y --si".into() }));
        }
        if !carpeta.is_dir() {
            bail!("No existe la carpeta de Dropbox de Mantis Web {}", carpeta.display());
        }
        let hash = empaquetado::sha256_archivo(&self.zip_final)?;
        if destino.exists() {
            if empaquetado::sha256_archivo(&destino)? == hash {
                ok("Ese ZIP ya está en Dropbox, idéntico");
            } else if !self.opciones.reemplazar || !self.confirmar(&format!("{} ya existe con otro contenido. ¿Reemplazarlo?", destino.display()), false)? {
                bail!("{} ya existe con otro contenido: no se sobrescribe sin autorización (--reemplazar)", destino.display());
            } else {
                fs::remove_file(&destino)?;
            }
        }
        if !destino.exists() {
            let (copiado, _) = crate::archivos::copiar_con_progreso(&self.zip_final, &carpeta)?;
            if empaquetado::sha256_archivo(&copiado)? != hash {
                bail!("La copia en {} no coincide con el ZIP generado (SHA-256 distinto)", copiado.display());
            }
            ok(format!("Subido a {} (SHA-256 verificado); Dropbox lo sincroniza solo", copiado.display()));
        }
        self.generados.push(format!("Dropbox: {}", destino.display()));
        // Dropbox queda solo con la versión nueva: la anterior pasa a la carpeta local de respaldo (una sola)
        let viejos: Vec<PathBuf> = proyecto::listar_zips(&carpeta)?.into_iter().filter(|z| z.0 < self.version).map(|z| z.1).collect();
        if !viejos.is_empty() {
            if self.confirmar(&empaquetado::pregunta_archivar(&viejos, &self.cfg.anteriores, self.cfg.conservar_anterior), true)? {
                for h in empaquetado::archivar_anteriores(&viejos, Path::new(&self.cfg.anteriores), self.cfg.conservar_anterior, |n| proyecto::version_de_nombre_zip(n).is_some())? {
                    info(h);
                }
            }
        }
        Ok(Estado::Hecha)
    }

    fn svn(&mut self) -> Result<Estado> {
        let copia = self.csproj().parent().unwrap_or(Path::new(".")).to_path_buf();
        let cliente = svn::detectar(&self.cfg.svn);
        info(format!("Archivo: {}", self.csproj().display()));
        if self.opciones.dry_run {
            info("Se preguntaría «¿Hacer commit SVN?» y el mensaje.");
            return Ok(Estado::Simulada);
        }
        let Some(cliente) = cliente else {
            bail!("No se encontró svn.exe ni TortoiseSVN: instalá las herramientas de línea de comandos de TortoiseSVN");
        };
        if self.version_del_csproj() != Some(self.version) {
            bail!("MantisWeb.csproj no tiene la versión {}: no se commitea", self.version);
        }
        let mensaje = match (&self.mensaje_svn, self.opciones.interactivo) {
            (Some(m), _) => m.clone(),
            (None, true) => dialoguer::Input::<String>::with_theme(&ColorfulTheme::default()).with_prompt("Mensaje del commit").default(format!("Versión Web {}", self.version)).interact_text()?,
            (None, false) => format!("Versión Web {}", self.version),
        };
        match cliente {
            Cliente::Cli(exe) => {
                match svn::estado(&exe, &copia, self.csproj())? {
                    EstadoSvn::SinCambios => return Ok(Estado::Omitida("el csproj no tiene cambios para commitear".into())),
                    EstadoSvn::Modificado => {}
                    EstadoSvn::SinVersionar => bail!("{} no está versionado en SVN", self.csproj().display()),
                    EstadoSvn::Otro(x) => bail!("El csproj está en estado SVN '{x}' (¿conflicto?): resolvelo antes"),
                }
                println!("    Se commitea: M {}\n    Mensaje: {mensaje}", self.csproj().display());
                if !self.autorizada("¿Hacer commit SVN del csproj?", self.opciones.svn_ok)? {
                    return Ok(Estado::Omitida(if self.opciones.interactivo { "el usuario no hizo el commit".into() } else { "en consola requiere --svn y --si".into() }));
                }
                let (rev, salida) = svn::commit(&exe, &copia, &[self.csproj().to_path_buf()], &mensaje)?;
                match rev {
                    Some(r) => ok(format!("Commit SVN realizado: revisión {r}")),
                    None => ok(format!("Commit SVN realizado\n{}", salida.trim())),
                }
                self.generados.push(format!("SVN: {}", rev.map_or("commit realizado".to_owned(), |r| format!("revisión {r}"))));
                Ok(Estado::Hecha)
            }
            Cliente::Tortoise(exe) => {
                if !self.opciones.interactivo {
                    aviso("Sin svn.exe el commit abre el diálogo de TortoiseSVN: por consola no se hace; usá el menú o instalá las herramientas de línea de comandos.");
                    return Ok(Estado::Omitida("por consola requiere svn.exe".into()));
                }
                if !self.autorizada("¿Abrir el diálogo de commit de TortoiseSVN con el csproj?", true)? {
                    return Ok(Estado::Omitida("el usuario no hizo el commit".into()));
                }
                svn::commit_tortoise(&exe, &[self.csproj().to_path_buf()], &mensaje)?;
                aviso("TortoiseSVN se cerró: la herramienta no puede verificar si se hizo el commit; revisalo.");
                Ok(Estado::Hecha)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detecta_un_archivo_solo_en_la_nube() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a.zip");
        fs::write(&f, b"x").unwrap();
        assert!(!solo_en_la_nube(&f));
        assert!(Command::new("attrib").arg("+O").arg(&f).status().unwrap().success());
        assert!(solo_en_la_nube(&f));
    }

    #[test]
    fn elige_el_sdk_9_mas_alto_ignorando_el_10_y_los_preview() {
        let l = "8.0.404 [C:\\d]\n9.0.301 [C:\\d]\n9.0.318 [C:\\d]\n9.0.400-preview.1 [C:\\d]\n10.0.405 [C:\\d]\n";
        assert_eq!(elegir_sdk(l, 9).unwrap(), "9.0.318");
        assert!(elegir_sdk("10.0.405 [C:\\d]\n", 9).is_err());
    }

    fn cfg(dir: &Path) -> ConfigWeb {
        let mut c = ConfigWeb::default();
        c.dropbox = dir.join("drop").display().to_string();
        c.destino = dir.join("dest").display().to_string();
        c.anteriores = dir.join("ant").display().to_string();
        c.databases = dir.join("db").display().to_string();
        c.proyecto = dir.join("sol/MantisWeb/MantisWeb.csproj").display().to_string();
        c
    }

    fn delta(db: &Path, t: TipoScript, n: u32, acumulado: bool) {
        let p = if acumulado { acum::ruta_acumulado(db, t, n) } else { acum::ruta_delta(db, t, n) };
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"x").unwrap();
    }

    #[test]
    fn propone_subversion_y_ofrece_la_alternativa_con_el_incremental_sin_acumulativo() {
        let t = tempfile::tempdir().unwrap();
        let c = cfg(t.path());
        fs::create_dir_all(&c.dropbox).unwrap();
        fs::write(Path::new(&c.dropbox).join("MantisWeb 59.2052.1.zip"), b"x").unwrap();
        fs::write(Path::new(&c.dropbox).join("Agente.zip"), b"x").unwrap(); // ajeno: se ignora
        let db = Path::new(&c.databases);
        for t in [TipoScript::Comun, TipoScript::ContAgro] {
            let n = if t == TipoScript::Comun { 59 } else { 2052 };
            delta(db, t, n, true);
            delta(db, t, n, false);
        }
        let s = sugerir(&c).unwrap();
        assert_eq!(s.propuesta, Version::nueva(59, 2052, 2));
        assert!(s.alternativa.is_none());
        // aparece Actualizacion_2053 sin acumulativo: la propuesta segura sigue siendo la sub-versión
        delta(db, TipoScript::ContAgro, 2053, false);
        let s = sugerir(&c).unwrap();
        assert_eq!(s.propuesta, Version::nueva(59, 2052, 2));
        assert_eq!(s.alternativa, Some(Version::nueva(59, 2053, 1)));
    }

    #[test]
    fn claves_y_etapas() {
        assert_eq!(Etapa::desde_clave("EMPAQUETAR"), Some(Etapa::Zip));
        for e in Etapa::TODAS {
            assert_eq!(Etapa::desde_clave(e.clave()), Some(e));
        }
        assert_eq!(etapas_zip().len(), 6);
        assert!(!etapas_zip().contains(&Etapa::Dropbox));
    }

    #[test]
    fn dry_run_no_modifica_nada() {
        let t = tempfile::tempdir().unwrap();
        let mut c = Contexto::nuevo(cfg(t.path()), Version::nueva(59, 2052, 2), Opciones { dry_run: true, ..Default::default() });
        let r = c.ejecutar(etapas_completo());
        assert_eq!(r, SALIDA_FALLA); // la versión del csproj no existe, pero no se escribe nada
        assert!(!t.path().join("dest").exists());
    }

    #[test]
    fn zip_y_dropbox_archivan_la_version_anterior() {
        let t = tempfile::tempdir().unwrap();
        let c = cfg(t.path());
        let v = Version::nueva(59, 2052, 2);
        let (drop, dest) = (PathBuf::from(&c.dropbox), PathBuf::from(&c.destino));
        fs::create_dir_all(&drop).unwrap();
        fs::create_dir_all(&dest).unwrap();
        fs::write(drop.join("MantisWeb 59.2052.1.zip"), b"anterior").unwrap();
        fs::write(drop.join("Agente.zip"), b"ajeno").unwrap();
        fs::write(dest.join(proyecto::nombre_zip(v)), b"nuevo").unwrap();
        let o = Opciones { si: true, publicar_ok: true, ..Default::default() };
        let mut x = Contexto::nuevo(c.clone(), v, o);
        assert_eq!(x.ejecutar(vec![Etapa::Dropbox]), SALIDA_OK);
        assert_eq!(fs::read(drop.join("MantisWeb 59.2052.2.zip")).unwrap(), b"nuevo");
        assert!(!drop.join("MantisWeb 59.2052.1.zip").exists());
        assert_eq!(fs::read(Path::new(&c.anteriores).join("MantisWeb 59.2052.1.zip")).unwrap(), b"anterior");
        assert!(drop.join("Agente.zip").exists()); // lo demás de la carpeta no se toca
    }
}
