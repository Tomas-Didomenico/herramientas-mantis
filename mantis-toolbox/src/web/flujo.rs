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
use indicatif::ProgressBar;

use crate::actualizar::TipoScript;
use crate::config::ConfigWeb;
use crate::versiones::{
    cerrar_zip, commitear, commitear_con_tortoise, correr_etapas, escribir_con_respaldo, fallo_hasta, mostrar_resumen, publicar_zip, restaurar_original, Estado,
    Opciones, Publicacion, Resultados, ValidacionFallida, SALIDA_OK, SALIDA_USO,
};
use crate::web::{proyecto, validacion};
use crate::winforms::acumulativo as acum;
use crate::winforms::svn::{self, Cliente, Estado as EstadoSvn};
use crate::winforms::validacion::{SQL_COMUN_DLL, SQL_CONTAGRO_DLL};
use crate::winforms::version::Version;
use crate::consola::{aviso, info, ok, titulo};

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
    let propuesta = Version::nueva(ma, ba, revision(ma, ba));

    let mut avisos = Vec::new();
    match zips.last() {
        None => avisos.push("No se encontró ningún ZIP de Mantis Web en Dropbox.".to_owned()),
        Some((z, _)) if (z.minor, z.build) == (propuesta.minor, propuesta.build) => {
            avisos.push(format!("Sub-versión de {z}: solo sube la Revisión (las subversiones de Web son independientes de las de Win)."));
        }
        _ => {}
    }
    if ultimo_comun.unwrap_or(0) > ma || ultimo_contagro.unwrap_or(0) > ba {
        avisos.push(format!(
            "Hay un incremental sin acumulativo (Comun {}, ContAgro {}): Web lleva los acumulativos, así que para incluirlo primero hay que armar esa versión en Win.",
            ultimo_comun.map_or("-".into(), |n| n.to_string()),
            ultimo_contagro.map_or("-".into(), |n| n.to_string())
        ));
    }
    Ok(Sugerencia { zips, ultimo_comun, ultimo_contagro, acumulado_comun, acumulado_contagro, propuesta, avisos })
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
    resultados: Resultados<Etapa>,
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
            match self.opciones.confirmar(&format!("¿Armar Mantis Web {} con estas etapas?", self.version), true) {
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
        let (resultados, codigo) = correr_etapas(orden, Etapa::nombre, |e| self.ejecutar_etapa(e));
        self.resultados = resultados;
        if fallo_hasta(&self.resultados, Etapa::Zip) {
            if let Some(original) = self.csproj_original.take() {
                restaurar_original(self.csproj(), original);
            }
        }
        if codigo != SALIDA_OK {
            aviso("Se detuvieron las etapas siguientes.");
        }
        self.resumen(t0.elapsed(), codigo);
        codigo
    }

    fn resumen(&self, total: Duration, codigo: i32) {
        mostrar_resumen(&self.resultados, Etapa::nombre, &self.generados, total);
        let commiteado = self.resultados.iter().any(|(e, r, _)| *e == Etapa::Svn && r == "hecha");
        if codigo == SALIDA_OK && !self.opciones.dry_run && self.csproj_original.is_some() && !commiteado {
            info("MantisWeb.csproj quedó modificado (no se hizo commit): revisalo y commitealo cuando corresponda.");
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
            let errores: Vec<&str> = texto.lines().filter(|l| l.to_ascii_lowercase().contains("error") && !l.contains(": warning ")).take(12).collect();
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
        if let Err(e) = self.scripts_de_la_version() {
            problemas.push(e.to_string());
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
        if !self.opciones.confirmar("¿Modificar MantisWeb.csproj?", true)? {
            bail!("Cancelado por el usuario: el csproj no se modificó");
        }
        escribir_con_respaldo(&ruta, &original, &nuevo)?;
        self.csproj_original = Some(original);
        Ok(Estado::Hecha)
    }

    /// Los acumulativos de la versión y el lugar donde los toma el csproj: `desarrollo\build`, como `.dll`.
    fn scripts_de_la_version(&self) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let build = self.csproj().ancestors().nth(3).unwrap_or(Path::new(".")).join("build");
        let mut scripts = Vec::new();
        for (t, n, dll) in [(TipoScript::Comun, self.version.minor, SQL_COMUN_DLL), (TipoScript::ContAgro, self.version.build, SQL_CONTAGRO_DLL)] {
            let origen = acum::ruta_acumulado(Path::new(&self.cfg.databases), t, n);
            let Ok(script) = fs::read(&origen) else {
                bail!("No existe el acumulado {} {n:04}: {} (actualizá SVN o armá antes esa versión en Win)", acum::nombre_tipo(t), origen.display());
            };
            let (errores, _) = acum::validar(&script, t, n);
            if !errores.is_empty() {
                bail!("{} no es válido: {}", origen.display(), errores.join("; "));
            }
            scripts.push((build.join(dll), script));
        }
        Ok(scripts)
    }

    /// El publish incluye los scripts que haya en `build` y falla si no son los de la versión. Si no lo son, se
    /// copian los acumulativos que ya armó Win (con respaldo y sin preguntar: `build` es una salida local).
    fn dejar_scripts_en_build(&self) -> Result<()> {
        let mut scripts = self.scripts_de_la_version()?;
        scripts.retain(|(dll, script)| fs::read(dll).map_or(true, |actual| actual != *script));
        for (dll, _) in &scripts {
            info(format!("{} → acumulado de la versión {}", dll.display(), self.version));
        }
        if self.opciones.dry_run {
            return Ok(());
        }
        for (dll, script) in &scripts {
            if dll.exists() {
                escribir_con_respaldo(dll, &fs::read(dll)?, script)?;
            } else {
                fs::create_dir_all(dll.parent().unwrap_or(Path::new(".")))?;
                fs::write(dll, script).with_context(|| format!("No se pudo escribir {}", dll.display()))?;
            }
        }
        ok("Scripts de actualización de la versión en build");
        Ok(())
    }

    fn publicar(&mut self) -> Result<Estado> {
        let args: Vec<String> = ["publish".to_owned(), self.cfg.proyecto.clone(), "-c".into(), "Release".into(), "-o".into(), self.carpeta_trabajo.display().to_string(), "-nologo".into(), "-v:minimal".into()].to_vec();
        info(format!("dotnet {}", args.join(" ")));
        if self.opciones.dry_run {
            self.dejar_scripts_en_build()?;
            return Ok(Estado::Simulada);
        }
        if self.version_del_csproj() != Some(self.version) {
            bail!("MantisWeb.csproj no tiene la versión {}: publicar ahora generaría otra versión", self.version);
        }
        self.dejar_scripts_en_build()?;
        if fs::read_dir(&self.carpeta_trabajo).map_or(false, |mut d| d.next().is_some()) {
            let hay_permiso = self.opciones.interactivo || self.opciones.reemplazar;
            if !hay_permiso || !self.opciones.confirmar(&format!("{} ya existe. ¿Borrarla y volver a publicar?", self.carpeta_trabajo.display()), true)? {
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
        ok(format!("Publicado en {} ({})", self.carpeta_trabajo.display(), crate::consola::humano(t.elapsed().as_secs())));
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
        let reemplazar = self.opciones.reemplazo_autorizado(&self.zip_final)?;
        let tmp = Path::new(&self.cfg.destino).join(format!("{}.parcial", proyecto::nombre_zip(self.version)));
        let _ = fs::remove_file(&tmp);
        let inicio = Instant::now();
        let archivos = proyecto::crear_zip(&self.carpeta_trabajo, &tmp, self.cfg.nivel_zip).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        cerrar_zip(&tmp, &self.zip_final, reemplazar, archivos, inicio, &mut self.generados)?;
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
        let publicacion = Publicacion {
            version: self.version,
            zip: &self.zip_final,
            carpeta: &carpeta,
            anteriores: &self.cfg.anteriores,
            conservar_anterior: self.cfg.conservar_anterior,
            listar_zips: proyecto::listar_zips,
            version_de_nombre: proyecto::version_de_nombre_zip,
            archivar_si_identico: true,
        };
        publicar_zip(&self.opciones, &publicacion, &mut self.generados)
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
        let mensaje = self.opciones.mensaje_commit(&self.mensaje_svn, format!("Versión Web {}", self.version))?;
        match cliente {
            Cliente::Cli(exe) => {
                match svn::estado(&exe, &copia, self.csproj())? {
                    EstadoSvn::SinCambios => return Ok(Estado::Omitida("el csproj no tiene cambios para commitear".into())),
                    EstadoSvn::Modificado => {}
                    EstadoSvn::SinVersionar => bail!("{} no está versionado en SVN", self.csproj().display()),
                    EstadoSvn::Otro(x) => bail!("El csproj está en estado SVN '{x}' (¿conflicto?): resolvelo antes"),
                }
                println!("    Se commitea: M {}\n    Mensaje: {mensaje}", self.csproj().display());
                if !self.opciones.autorizada("¿Hacer commit SVN del csproj?", self.opciones.svn_ok)? {
                    return Ok(Estado::Omitida(if self.opciones.interactivo { "el usuario no hizo el commit".into() } else { "en consola requiere --svn y --si".into() }));
                }
                commitear(&exe, &copia, &[self.csproj().to_path_buf()], &mensaje, &mut self.generados)
            }
            Cliente::Tortoise(exe) => {
                if !self.opciones.interactivo {
                    aviso("Sin svn.exe el commit abre el diálogo de TortoiseSVN: por consola no se hace; usá el menú o instalá las herramientas de línea de comandos.");
                    return Ok(Estado::Omitida("por consola requiere svn.exe".into()));
                }
                if !self.opciones.autorizada("¿Abrir el diálogo de commit de TortoiseSVN con el csproj?", true)? {
                    return Ok(Estado::Omitida("el usuario no hizo el commit".into()));
                }
                commitear_con_tortoise(&exe, &[self.csproj().to_path_buf()], &mensaje)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::versiones::SALIDA_FALLA;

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
    fn propone_subversion_y_avisa_del_incremental_sin_acumulativo() {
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
        assert!(!s.avisos.iter().any(|a| a.contains("sin acumulativo")));
        // aparece Actualizacion_2053 sin acumulativo: la propuesta segura sigue siendo la sub-versión
        delta(db, TipoScript::ContAgro, 2053, false);
        let s = sugerir(&c).unwrap();
        assert_eq!(s.propuesta, Version::nueva(59, 2052, 2));
        assert!(s.avisos.iter().any(|a| a.contains("sin acumulativo")));
    }

    #[test]
    fn deja_en_build_los_scripts_de_la_version() {
        let t = tempfile::tempdir().unwrap();
        let c = cfg(&t.path().join("desarrollo"));
        let db = PathBuf::from(&c.databases);
        let script = |t: TipoScript, n: u32| {
            let cierre = if t == TipoScript::ContAgro { "\r\nexec sp_UpdateStatistics" } else { "" };
            let p = acum::ruta_acumulado(&db, t, n);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let s = format!("CREATE PROCEDURE [AlterTable_{n:04}]\r\nAS\r\nSELECT 1\r\nGO\r\n\r\nexec AlterTable_{n:04}\r\n{cierre}");
            fs::write(p, &s).unwrap();
            s.into_bytes()
        };
        let (comun, contagro) = (script(TipoScript::Comun, 59), script(TipoScript::ContAgro, 2068));
        let build = t.path().join("desarrollo/build");
        let ctx = |v, o| Contexto::nuevo(c.clone(), v, o);
        let v = Version::nueva(59, 2068, 1);

        ctx(v, Opciones { dry_run: true, ..Default::default() }).dejar_scripts_en_build().unwrap();
        assert!(!build.exists());
        ctx(v, Opciones::default()).dejar_scripts_en_build().unwrap();
        assert_eq!(fs::read(build.join(SQL_COMUN_DLL)).unwrap(), comun);
        assert_eq!(fs::read(build.join(SQL_CONTAGRO_DLL)).unwrap(), contagro);
        // Uno viejo se reemplaza solo; en dry-run no se toca
        fs::write(build.join(SQL_CONTAGRO_DLL), b"viejo").unwrap();
        ctx(v, Opciones { dry_run: true, ..Default::default() }).dejar_scripts_en_build().unwrap();
        assert_eq!(fs::read(build.join(SQL_CONTAGRO_DLL)).unwrap(), b"viejo");
        ctx(v, Opciones::default()).dejar_scripts_en_build().unwrap();
        assert_eq!(fs::read(build.join(SQL_CONTAGRO_DLL)).unwrap(), contagro);
        // Sin acumulado, o con uno a medio hacer, no se arma
        assert!(ctx(Version::nueva(59, 2069, 1), Opciones::default()).scripts_de_la_version().is_err());
        delta(&db, TipoScript::ContAgro, 2069, true);
        assert!(ctx(Version::nueva(59, 2069, 1), Opciones::default()).scripts_de_la_version().is_err());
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
