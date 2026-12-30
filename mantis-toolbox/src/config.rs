//! Configuración persistente en `MantisToolbox.toml` (antes `ActualizadorBases.toml`), junto al .exe (sigue siendo portable).
//!
//! Prioridad de valores: parámetros de línea de comando > variables de entorno > archivo > por defecto.
//! La contraseña de SQL se guarda cifrada con DPAPI de Windows (solo la puede descifrar el mismo
//! usuario de Windows en el mismo equipo).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use console::style;
use dialoguer::{theme::ColorfulTheme, Confirm, Input, Password, Select};
use serde::{Deserialize, Serialize};

use crate::bases::limpieza::{self, Protegida};
use crate::sql::{Autenticacion, Conexion};

pub const SERVIDOR_POR_DEFECTO: &str = r".\MANTIS2019";
pub const DESTINO_POR_DEFECTO: &str = r"C:\Bases Clientes";
pub const SCRIPTS_POR_DEFECTO: &str = r"C:\mantis\desarrollo\MantisNet.Databases";
const NOMBRE_ARCHIVO: &str = "MantisToolbox.toml";
/// Nombre usado hasta la v1.0.0; se sigue leyendo si no existe el nuevo.
const NOMBRE_ARCHIVO_ANTERIOR: &str = "ActualizadorBases.toml";
pub const SOLUCION_POR_DEFECTO: &str = r"C:\mantis\desarrollo\Mantis.sln";
pub const VISUAL_STUDIO_POR_DEFECTO: &str = r"C:\Program Files (x86)\Microsoft Visual Studio 9.0\Common7\IDE\devenv.exe";
pub const BUILD_POR_DEFECTO: &str = r"C:\mantis\desarrollo\build";
pub const VERSIONES_DESTINO_POR_DEFECTO: &str = r"C:\mantis\versiones";
pub const ANTERIORES_WIN_POR_DEFECTO: &str = r"C:\mantis\versiones\anteriores\win";
pub const WEB_PROYECTO_POR_DEFECTO: &str = r"C:\mantis\desarrollo\MantisWeb8.0\MantisWeb\MantisWeb.csproj";
pub const WEB_DESTINO_POR_DEFECTO: &str = r"C:\mantis\versiones\web";
pub const WEB_ANTERIORES_POR_DEFECTO: &str = r"C:\mantis\versiones\anteriores\web";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TipoAuth {
    #[default]
    Windows,
    Sql,
}

/// Qué hacer con el script de actualización al restaurar una base desde la carpeta local.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ActualizarAlRestaurar {
    /// Pregunta si se quiere actualizar con el último script.
    #[default]
    Preguntar,
    /// Actualiza siempre, sin preguntar.
    Automatico,
}

impl ActualizarAlRestaurar {
    pub fn describir(self) -> &'static str {
        match self {
            ActualizarAlRestaurar::Preguntar => "preguntar",
            ActualizarAlRestaurar::Automatico => "automático (sin preguntar)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigSql {
    /// "EQUIPO\INSTANCIA", "EQUIPO\INSTANCIA,PUERTO", "EQUIPO,PUERTO". "." = este equipo.
    pub servidor: String,
    /// "windows" o "sql"
    pub autenticacion: TipoAuth,
    pub usuario: String,
    /// Contraseña cifrada con DPAPI (hex). La escribe la herramienta desde el menú Configuración.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub contrasenia_protegida: String,
    /// Alternativa en texto plano (solo si se edita el archivo a mano; al guardar desde el menú se cifra).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub contrasenia: String,
}

impl Default for ConfigSql {
    fn default() -> Self {
        ConfigSql {
            servidor: SERVIDOR_POR_DEFECTO.into(),
            autenticacion: TipoAuth::Windows,
            usuario: String::new(),
            contrasenia_protegida: String::new(),
            contrasenia: String::new(),
        }
    }
}

/// Sección `[winforms]`: armado de versiones de Mantis Win.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigWinforms {
    /// Solución de Visual Studio 2008 (Mantis.sln).
    pub solucion: String,
    /// devenv.exe de Visual Studio 2008 (se usa devenv.com de la misma carpeta si existe).
    pub visual_studio: String,
    /// Carpeta de salida de la compilación (`build`).
    pub build: String,
    /// Carpeta MantisNet.Databases (por defecto, la misma de `scripts`).
    pub databases: String,
    /// Carpeta con los ZIP de versiones anteriores (`Version X.Y.Z.zip`).
    pub versiones_anteriores: String,
    /// Carpeta donde se arma la versión nueva (subcarpeta de trabajo y ZIP final).
    pub destino: String,
    /// svn.exe para el commit de la versión. Vacío = autodetectar (PATH, TortoiseSVN, SlikSvn).
    pub svn: String,
    /// Carpeta local donde queda el ZIP anterior que se saca de Dropbox (se guarda uno solo).
    pub anteriores: String,
    /// Al subir una versión nueva: guardar la anterior en `anteriores` (true) o eliminarla (false).
    pub conservar_anterior: bool,
}

/// Sección `[web]`: armado de versiones de Mantis Web (`MantisWeb M.B.R.zip`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigWeb {
    /// MantisWeb.csproj (la versión está en su `<Version>`).
    pub proyecto: String,
    /// Carpeta de Dropbox con los ZIP de Mantis Web (por defecto, `00B - Actualizacion Mantis Web` dentro de `dropbox`).
    pub dropbox: String,
    /// Carpeta donde se publica y se arma el ZIP.
    pub destino: String,
    /// Carpeta local donde queda el ZIP anterior que se saca de Dropbox (se guarda uno solo).
    pub anteriores: String,
    pub conservar_anterior: bool,
    /// Nivel de compresión deflate (1-9) para los archivos que no vienen ya comprimidos.
    pub nivel_zip: i64,
    /// svn.exe (vacío = autodetectar).
    pub svn: String,
    /// MantisNet.Databases: se toma de `scripts` (no se guarda en el archivo).
    #[serde(skip)]
    pub databases: String,
}

impl Default for ConfigWeb {
    fn default() -> Self {
        ConfigWeb {
            proyecto: WEB_PROYECTO_POR_DEFECTO.into(),
            dropbox: web_de(&PathBuf::from(env::var("USERPROFILE").unwrap_or_default()).join("Dropbox").to_string_lossy()),
            destino: WEB_DESTINO_POR_DEFECTO.into(),
            anteriores: WEB_ANTERIORES_POR_DEFECTO.into(),
            conservar_anterior: true,
            nivel_zip: 6,
            svn: String::new(),
            databases: SCRIPTS_POR_DEFECTO.into(),
        }
    }
}

impl Default for ConfigWinforms {
    fn default() -> Self {
        ConfigWinforms {
            solucion: SOLUCION_POR_DEFECTO.into(),
            visual_studio: VISUAL_STUDIO_POR_DEFECTO.into(),
            build: BUILD_POR_DEFECTO.into(),
            databases: SCRIPTS_POR_DEFECTO.into(),
            versiones_anteriores: PathBuf::from(env::var("USERPROFILE").unwrap_or_default())
                .join("Dropbox")
                .join("00-Actualizacion Mantis")
                .to_string_lossy()
                .into_owned(),
            destino: VERSIONES_DESTINO_POR_DEFECTO.into(),
            svn: String::new(),
            anteriores: ANTERIORES_WIN_POR_DEFECTO.into(),
            conservar_anterior: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Carpeta de Dropbox donde se buscan los backups.
    pub dropbox: String,
    /// Carpeta local donde se copian los backups (una subcarpeta por cliente).
    pub destino: String,
    /// Carpeta con backups locales para "Restaurar una base desde una carpeta local".
    /// Vacío = sin configurar.
    pub backups_locales: String,
    /// Carpeta MantisNet.Databases con los scripts de actualización.
    pub scripts: String,
    /// Al restaurar una base desde la carpeta local: "preguntar" o "automatico".
    pub actualizar_al_restaurar_local: ActualizarAlRestaurar,
    pub sql: ConfigSql,
    pub winforms: ConfigWinforms,
    pub web: ConfigWeb,
    /// `winforms.databases` sigue a `scripts` mientras no se haya fijado otra carpeta en `[winforms]`.
    #[serde(skip)]
    pub heredar_databases: bool,
    /// `winforms.versiones_anteriores` sigue a `dropbox` (subcarpeta de versiones) mientras no se haya fijado.
    #[serde(skip)]
    pub heredar_versiones: bool,
    /// `web.dropbox` sigue a `dropbox` mientras no se haya fijado en `[web]`.
    #[serde(skip)]
    pub heredar_web: bool,
}

fn web_de(dropbox: &str) -> String {
    Path::new(dropbox).join("00B - Actualizacion Mantis Web").to_string_lossy().into_owned()
}

fn versiones_de(dropbox: &str) -> String {
    Path::new(dropbox).join("00-Actualizacion Mantis").to_string_lossy().into_owned()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            dropbox: PathBuf::from(env::var("USERPROFILE").unwrap_or_default())
                .join("Dropbox")
                .to_string_lossy()
                .into_owned(),
            destino: DESTINO_POR_DEFECTO.into(),
            backups_locales: String::new(),
            scripts: SCRIPTS_POR_DEFECTO.into(),
            actualizar_al_restaurar_local: ActualizarAlRestaurar::Preguntar,
            sql: ConfigSql::default(),
            winforms: ConfigWinforms::default(),
            web: ConfigWeb::default(),
            heredar_databases: true,
            heredar_versiones: true,
            heredar_web: true,
        }
    }
}

pub fn ruta_archivo() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
        .join(NOMBRE_ARCHIVO)
}

impl Config {
    /// Lee el archivo; si no existe devuelve los valores por defecto. Devuelve también si existía.
    pub fn cargar() -> Result<(Config, bool)> {
        let mut ruta = ruta_archivo();
        if !ruta.is_file() {
            // Compatibilidad: configuración de las versiones anteriores (se migra al nombre nuevo al guardar)
            let vieja = ruta.with_file_name(NOMBRE_ARCHIVO_ANTERIOR);
            if !vieja.is_file() {
                return Ok((Config::default(), false));
            }
            ruta = vieja;
        }
        let texto = fs::read_to_string(&ruta)
            .with_context(|| format!("No se pudo leer la configuración {}", ruta.display()))?;
        let cfg: Config = toml::from_str(&texto).map_err(|e| {
            let detalle = e.to_string();
            let minus = detalle.to_ascii_lowercase();
            // La pista de las barras solo cuando el error viene de un "\" dentro de comillas dobles
            let pista_rutas = if minus.contains("escape") || minus.contains("unicode") {
                "\n      → Las rutas van entre comillas simples: dropbox = 'C:\\Users\\yo\\Dropbox' \
                 (con comillas dobles hay que duplicar las barras: \"C:\\\\Users\\\\yo\")."
            } else {
                ""
            };
            anyhow::anyhow!(
                "El archivo de configuración {} tiene un error de formato:\n{}{pista_rutas}\n      \
                 → Corregilo a mano o borralo para volver a los valores por defecto.",
                ruta.display(),
                detalle.lines().map(|l| format!("        | {l}")).collect::<Vec<_>>().join("\n")
            )
        })?;
        let valor: toml::Value = toml::from_str(&texto).unwrap_or(toml::Value::Table(Default::default()));
        let tiene = |k: &str| valor.get("winforms").and_then(|w| w.get(k)).is_some();
        let mut cfg = cfg;
        cfg.heredar_databases = !tiene("databases") || cfg.winforms.databases == cfg.scripts;
        cfg.heredar_versiones = !tiene("versiones_anteriores") || cfg.winforms.versiones_anteriores == versiones_de(&cfg.dropbox);
        let tiene_web = valor.get("web").and_then(|w| w.get("dropbox")).is_some();
        cfg.heredar_web = !tiene_web || cfg.web.dropbox == web_de(&cfg.dropbox);
        cfg.aplicar_herencia();
        Ok((cfg, true))
    }

    /// Lo que no se fijó en `[winforms]` se toma de `scripts` y `dropbox`.
    pub fn aplicar_herencia(&mut self) {
        if self.heredar_databases {
            self.winforms.databases = self.scripts.clone();
        }
        if self.heredar_versiones {
            self.winforms.versiones_anteriores = versiones_de(&self.dropbox);
        }
        if self.heredar_web {
            self.web.dropbox = web_de(&self.dropbox);
        }
        self.web.databases = self.winforms.databases.clone();
        self.ubicar_desarrollo();
    }

    /// La carpeta de desarrollo está en distinto lugar en cada equipo, pero adentro es igual: si la solución o
    /// el csproj configurados no existen, se toman de la que contiene a `scripts` (MantisNet.Databases).
    fn ubicar_desarrollo(&mut self) {
        let Some(desarrollo) = Path::new(&self.scripts).parent() else { return };
        let solucion = desarrollo.join("Mantis.sln");
        if !Path::new(&self.winforms.solucion).is_file() && solucion.is_file() {
            self.winforms.solucion = solucion.to_string_lossy().into_owned();
            if !Path::new(&self.winforms.build).is_dir() {
                self.winforms.build = desarrollo.join("build").to_string_lossy().into_owned();
            }
        }
        let proyecto = desarrollo.join(r"MantisWeb8.0\MantisWeb\MantisWeb.csproj");
        if !Path::new(&self.web.proyecto).is_file() && proyecto.is_file() {
            self.web.proyecto = proyecto.to_string_lossy().into_owned();
        }
    }

    /// Configuración del armado de versiones Web (misma herencia y variables de entorno que Win).
    pub fn cargar_web() -> Result<ConfigWeb> {
        let mut cfg = Config::cargar()?.0;
        if let Ok(v) = env::var("MANTIS_SCRIPTS") { cfg.scripts = v; }
        if let Ok(v) = env::var("MANTIS_DROPBOX") { cfg.dropbox = v; }
        cfg.aplicar_herencia();
        Ok(cfg.web)
    }

    /// Configuración del armado de versiones: archivo + variables `MANTIS_SCRIPTS` / `MANTIS_DROPBOX`
    /// (las mismas que usa el resto de la herramienta) para lo que no esté fijado en `[winforms]`.
    pub fn cargar_winforms() -> Result<ConfigWinforms> {
        let mut cfg = Config::cargar()?.0;
        if let Ok(v) = env::var("MANTIS_SCRIPTS") { cfg.scripts = v; }
        if let Ok(v) = env::var("MANTIS_DROPBOX") { cfg.dropbox = v; }
        cfg.aplicar_herencia();
        Ok(cfg.winforms)
    }

    pub fn guardar(&self) -> Result<PathBuf> {
        let ruta = ruta_archivo();
        let mut c = self.clone();
        c.aplicar_herencia();
        let cuerpo = toml::to_string_pretty(&c).context("No se pudo serializar la configuración")?;
        let texto = format!(
            "# Configuración de Mantis Toolbox.\n\
             # Se puede editar a mano o desde la opción \"Configuración\" del menú.\n\
             # Rutas entre comillas simples: 'C:\\Bases Clientes'.\n\
             # autenticacion = \"windows\" o \"sql\". La contraseña se guarda cifrada (solo sirve para\n\
             # este usuario de Windows en este equipo); si la escribís a mano usá contrasenia = '...'.\n\n{cuerpo}"
        );
        fs::write(&ruta, texto)
            .with_context(|| format!("No se pudo guardar la configuración en {}", ruta.display()))?;
        Ok(ruta)
    }

    /// Arma la conexión SQL a partir de la configuración.
    pub fn conexion(&self) -> Result<Conexion> {
        let auth = match self.sql.autenticacion {
            TipoAuth::Windows => Autenticacion::Windows,
            TipoAuth::Sql => {
                if self.sql.usuario.trim().is_empty() {
                    bail!("La autenticación SQL está configurada pero falta el usuario (menú Configuración).");
                }
                let contrasenia = if !self.sql.contrasenia_protegida.is_empty() {
                    dpapi::descifrar(&self.sql.contrasenia_protegida).context(
                        "No se pudo descifrar la contraseña guardada (¿el archivo viene de otro equipo o usuario?). \
                         Volvé a cargarla en el menú Configuración.",
                    )?
                } else {
                    self.sql.contrasenia.clone()
                };
                Autenticacion::Sql {
                    usuario: self.sql.usuario.trim().to_owned(),
                    contrasenia,
                }
            }
        };
        Ok(Conexion {
            servidor: self.sql.servidor.trim().to_owned(),
            auth,
        })
    }

    fn describir_auth(&self) -> String {
        match self.sql.autenticacion {
            TipoAuth::Windows => "Windows (usuario actual)".into(),
            TipoAuth::Sql => {
                let pass = if !self.sql.contrasenia_protegida.is_empty() {
                    "contraseña guardada (cifrada)"
                } else if !self.sql.contrasenia.is_empty() {
                    "contraseña en texto plano"
                } else {
                    "sin contraseña"
                };
                format!("SQL Server - usuario {} ({pass})", self.sql.usuario)
            }
        }
    }
}

/// Carpetas que nunca se borran al vaciar la de backups, aunque `destino` esté mal configurado.
fn carpetas_protegidas(cfg: &Config) -> Vec<Protegida> {
    let padre = |r: &str| Path::new(r).parent().map(Path::to_path_buf).unwrap_or_default();
    let con_contenido = [PathBuf::from(&cfg.dropbox), PathBuf::from(&cfg.scripts), padre(&cfg.winforms.solucion), padre(&cfg.web.proyecto)];
    let perfil = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
    let solas = [
        PathBuf::from(&cfg.backups_locales),
        PathBuf::from(&cfg.winforms.destino),
        PathBuf::from(&cfg.winforms.anteriores),
        PathBuf::from(&cfg.web.destino),
        PathBuf::from(&cfg.web.anteriores),
        ruta_archivo().parent().map(Path::to_path_buf).unwrap_or_default(),
        perfil.join("Desktop"),
        perfil.join("Documents"),
        perfil.join("Downloads"),
    ];
    let proteger = |con_su_contenido| move |ruta| Protegida { ruta, con_su_contenido };
    con_contenido.into_iter().map(proteger(true)).chain(solas.into_iter().map(proteger(false))).collect()
}

fn estado_carpeta(ruta: &str) -> String {
    if Path::new(ruta).is_dir() {
        style("✔").green().to_string()
    } else {
        style("✖ no existe").red().to_string()
    }
}

fn pedir_carpeta(tema: &ColorfulTheme, titulo: &str, actual: &str, crear_si_falta: bool) -> Result<String> {
    loop {
        let nueva: String = Input::with_theme(tema)
            .with_prompt(titulo)
            .default(actual.to_owned())
            .interact_text()?;
        let nueva = nueva.trim().trim_matches('"').to_owned();
        if nueva.is_empty() {
            continue;
        }
        if Path::new(&nueva).is_dir() {
            return Ok(nueva);
        }
        if crear_si_falta {
            // La carpeta de backups se crea sola al restaurar
            println!("  {} La carpeta no existe todavía: se creará al restaurar.", style("•").dim());
            return Ok(nueva);
        }
        let usar = Confirm::with_theme(tema)
            .with_prompt(format!("La carpeta {nueva} no existe. ¿Usarla igual?"))
            .default(false)
            .interact()?;
        if usar {
            return Ok(nueva);
        }
    }
}

fn pedir_archivo(tema: &ColorfulTheme, titulo: &str, actual: &str) -> Result<String> {
    loop {
        let nueva: String = Input::with_theme(tema).with_prompt(titulo).default(actual.to_owned()).interact_text()?;
        let nueva = nueva.trim().trim_matches('"').to_owned();
        if nueva.is_empty() {
            continue;
        }
        if Path::new(&nueva).is_file()
            || Confirm::with_theme(tema)
                .with_prompt(format!("El archivo {nueva} no existe. ¿Usarlo igual?"))
                .default(false)
                .interact()?
        {
            return Ok(nueva);
        }
    }
}

/// Submenú de las rutas del armado de versiones Win. Devuelve true si hubo cambios.
fn menu_winforms(tema: &ColorfulTheme, w: &mut ConfigWinforms) -> Result<bool> {
    let mut cambios = false;
    loop {
        println!();
        let archivo_ok = |r: &str| if Path::new(r).is_file() { style("✔").green().to_string() } else { style("✖ no existe").red().to_string() };
        let opciones = vec![
            format!("Solución (.sln) ............. {}  {}", w.solucion, archivo_ok(&w.solucion)),
            format!("Visual Studio (devenv.exe) .. {}  {}", w.visual_studio, archivo_ok(&w.visual_studio)),
            format!("Carpeta build ............... {}  {}", w.build, estado_carpeta(&w.build)),
            format!("Carpeta MantisNet.Databases . {}  {}", w.databases, estado_carpeta(&w.databases)),
            format!("ZIP de versiones anteriores . {}  {}", w.versiones_anteriores, estado_carpeta(&w.versiones_anteriores)),
            format!("Carpeta de destino .......... {}", w.destino),
            format!("svn.exe (vacío = autodetectar) {}", if w.svn.is_empty() { "(auto)".to_string() } else { w.svn.clone() }),
            "Volver".to_string(),
        ];
        match Select::with_theme(tema).with_prompt("Armado de versiones Win").items(&opciones).default(0).interact()? {
            0 => w.solucion = pedir_archivo(tema, "Solución Mantis.sln", &w.solucion)?,
            1 => w.visual_studio = pedir_archivo(tema, "devenv.exe de Visual Studio 2008", &w.visual_studio)?,
            2 => w.build = pedir_carpeta(tema, "Carpeta build (salida de la compilación)", &w.build, false)?,
            3 => w.databases = pedir_carpeta(tema, "Carpeta MantisNet.Databases", &w.databases, false)?,
            4 => w.versiones_anteriores = pedir_carpeta(tema, "Carpeta con los ZIP de versiones anteriores", &w.versiones_anteriores, false)?,
            5 => w.destino = pedir_carpeta(tema, "Carpeta de destino de la versión nueva", &w.destino, true)?,
            6 => {
                let s: String = Input::with_theme(tema).with_prompt("Ruta de svn.exe (vacío = autodetectar)").default(w.svn.clone()).allow_empty(true).interact_text()?;
                w.svn = s.trim().trim_matches('"').to_owned();
            }
            _ => return Ok(cambios),
        }
        cambios = true;
    }
}

/// Menú interactivo para ver y modificar la configuración.
pub async fn menu_configuracion() -> Result<()> {
    let tema = ColorfulTheme::default();
    let (mut cfg, existia) = Config::cargar()?;
    let ruta = ruta_archivo();
    let mut cambios = false;

    println!();
    println!("{}", style("▌ Configuración").cyan().bold());
    println!(
        "  {} Archivo: {} {}",
        style("•").dim(),
        ruta.display(),
        if existia { style("(existente)").dim() } else { style("(se crea al guardar)").dim() }
    );

    loop {
        println!();
        let opciones = vec![
            format!("Carpeta de Dropbox ............ {}  {}", cfg.dropbox, estado_carpeta(&cfg.dropbox)),
            format!("Carpeta donde copiar backups .. {}", cfg.destino),
            if cfg.backups_locales.is_empty() {
                format!("Carpeta de bases locales ...... {}", style("(sin configurar)").yellow())
            } else {
                format!("Carpeta de bases locales ...... {}  {}", cfg.backups_locales, estado_carpeta(&cfg.backups_locales))
            },
            format!("Carpeta de scripts ............ {}  {}", cfg.scripts, estado_carpeta(&cfg.scripts)),
            format!(
                "Actualizar al restaurar local . {}",
                cfg.actualizar_al_restaurar_local.describir()
            ),
            format!("Servidor SQL .................. {}", cfg.sql.servidor),
            format!("Autenticación SQL ............. {}", cfg.describir_auth()),
            "Armado de versiones Win (rutas)...".to_string(),
            "Probar conexión a SQL Server".to_string(),
            "Vaciar la carpeta de backups copiados...".to_string(),
            "Restablecer valores por defecto".to_string(),
            if cambios { "Guardar y volver".to_string() } else { "Volver".to_string() },
            "Volver sin guardar".to_string(),
        ];
        let eleccion = Select::with_theme(&tema)
            .with_prompt("¿Qué querés modificar?")
            .items(&opciones)
            .default(0)
            .interact()?;

        match eleccion {
            0 => {
                cfg.dropbox = pedir_carpeta(&tema, "Carpeta de Dropbox", &cfg.dropbox, false)?;
                cambios = true;
            }
            1 => {
                cfg.destino = pedir_carpeta(&tema, "Carpeta local para guardar los backups", &cfg.destino, true)?;
                cambios = true;
            }
            2 => {
                let actual = if cfg.backups_locales.is_empty() { cfg.destino.clone() } else { cfg.backups_locales.clone() };
                cfg.backups_locales = pedir_carpeta(
                    &tema,
                    "Carpeta con backups locales para restaurar (se busca también en subcarpetas)",
                    &actual,
                    false,
                )?;
                cambios = true;
            }
            3 => {
                cfg.scripts = pedir_carpeta(&tema, "Carpeta MantisNet.Databases", &cfg.scripts, false)?;
                cfg.aplicar_herencia();
                cambios = true;
            }
            4 => {
                let actual = match cfg.actualizar_al_restaurar_local {
                    ActualizarAlRestaurar::Preguntar => 0,
                    ActualizarAlRestaurar::Automatico => 1,
                };
                let eleccion = Select::with_theme(&tema)
                    .with_prompt("Al restaurar una base desde la carpeta local, ¿actualizarla con el último script?")
                    .items(&[
                        "Preguntar cada vez",
                        "Automático: actualizar siempre sin preguntar",
                    ])
                    .default(actual)
                    .interact()?;
                cfg.actualizar_al_restaurar_local = if eleccion == 0 {
                    ActualizarAlRestaurar::Preguntar
                } else {
                    ActualizarAlRestaurar::Automatico
                };
                cambios = true;
            }
            5 => {
                let s: String = Input::with_theme(&tema)
                    .with_prompt(r"Servidor SQL (ej: .\MANTIS2019, SERVIDOR\INSTANCIA o SERVIDOR,1433)")
                    .default(cfg.sql.servidor.clone())
                    .interact_text()?;
                cfg.sql.servidor = s.trim().to_owned();
                cambios = true;
            }
            6 => {
                let actual = if cfg.sql.autenticacion == TipoAuth::Sql { 1 } else { 0 };
                let tipo = Select::with_theme(&tema)
                    .with_prompt("Tipo de autenticación")
                    .items(&[
                        "Windows (usuario actual, sin contraseña)",
                        "SQL Server (usuario y contraseña)",
                    ])
                    .default(actual)
                    .interact()?;
                if tipo == 0 {
                    cfg.sql.autenticacion = TipoAuth::Windows;
                } else {
                    cfg.sql.autenticacion = TipoAuth::Sql;
                    let usuario: String = Input::with_theme(&tema)
                        .with_prompt("Usuario SQL")
                        .default(if cfg.sql.usuario.is_empty() { "sa".into() } else { cfg.sql.usuario.clone() })
                        .interact_text()?;
                    cfg.sql.usuario = usuario.trim().to_owned();
                    let hay_guardada = !cfg.sql.contrasenia_protegida.is_empty() || !cfg.sql.contrasenia.is_empty();
                    let prompt = if hay_guardada {
                        "Contraseña (Enter = mantener la actual)"
                    } else {
                        "Contraseña"
                    };
                    let pass = Password::with_theme(&tema)
                        .with_prompt(prompt)
                        .allow_empty_password(true)
                        .interact()?;
                    if !pass.is_empty() || !hay_guardada {
                        cfg.sql.contrasenia_protegida = dpapi::cifrar(&pass)?;
                        cfg.sql.contrasenia.clear();
                    }
                }
                cambios = true;
            }
            7 => {
                if menu_winforms(&tema, &mut cfg.winforms)? {
                    cfg.heredar_databases = cfg.winforms.databases == cfg.scripts;
                    cfg.heredar_versiones = cfg.winforms.versiones_anteriores == versiones_de(&cfg.dropbox);
                    cambios = true;
                }
            }
            8 => match cfg.conexion() {
                Err(e) => println!("  {} {e:#}", style("✖").red().bold()),
                Ok(cx) => match crate::sql::conectar(&cx).await {
                    Ok(mut c) => {
                        let v = crate::sql::version_servidor(&mut c).await.unwrap_or_default();
                        println!("  {} Conexión correcta: {}", style("✔").green().bold(), style(v).dim());
                    }
                    Err(e) => println!("  {} {}", style("✖").red().bold(), style(format!("{e:#}")).red()),
                },
            },
            9 => {
                if let Err(e) = limpieza::vaciar_carpeta(Path::new(&cfg.destino), &carpetas_protegidas(&cfg)) {
                    println!("  {} {}", style("✖").red().bold(), style(format!("{e:#}")).red());
                }
            }
            10 => {
                if Confirm::with_theme(&tema)
                    .with_prompt("¿Restablecer todos los valores por defecto?")
                    .default(false)
                    .interact()?
                {
                    cfg = Config::default();
                    cambios = true;
                }
            }
            11 => {
                if cambios {
                    // Si la contraseña estaba en texto plano, se guarda cifrada
                    if !cfg.sql.contrasenia.is_empty() && cfg.sql.contrasenia_protegida.is_empty() {
                        cfg.sql.contrasenia_protegida = dpapi::cifrar(&cfg.sql.contrasenia)?;
                        cfg.sql.contrasenia.clear();
                    }
                    let ruta = cfg.guardar()?;
                    println!("  {} Configuración guardada en {}", style("✔").green().bold(), ruta.display());
                }
                return Ok(());
            }
            _ => {
                if cambios {
                    println!("  {} Cambios descartados.", style("⚠").yellow().bold());
                }
                return Ok(());
            }
        }
    }
}

/// Cifrado de la contraseña con DPAPI (CryptProtectData), atado al usuario de Windows.
mod dpapi {
    use anyhow::{anyhow, Result};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    // Entropía fija propia de la herramienta: evita que otro programa del mismo usuario
    // descifre el dato "por casualidad" sin saber que es de ActualizadorBases.
    const ENTROPIA: &[u8] = b"HerramientasMantis.ActualizadorBases";

    fn blob(datos: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: datos.len() as u32,
            pbData: datos.as_ptr() as *mut u8,
        }
    }

    pub fn cifrar(texto: &str) -> Result<String> {
        let entrada = blob(texto.as_bytes());
        let entropia = blob(ENTROPIA);
        let mut salida = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        let ok = unsafe {
            CryptProtectData(&entrada, null(), &entropia, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut salida)
        };
        if ok == 0 {
            return Err(anyhow!("No se pudo cifrar la contraseña: {}", std::io::Error::last_os_error()));
        }
        let bytes = unsafe { std::slice::from_raw_parts(salida.pbData, salida.cbData as usize) }.to_vec();
        unsafe { LocalFree(salida.pbData as _) };
        Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    pub fn descifrar(hex: &str) -> Result<String> {
        let hex = hex.trim();
        if hex.len() % 2 != 0 {
            return Err(anyhow!("contraseña cifrada inválida"));
        }
        let datos = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<Vec<u8>, _>>()
            .map_err(|_| anyhow!("contraseña cifrada inválida"))?;
        let entrada = blob(&datos);
        let entropia = blob(ENTROPIA);
        let mut salida = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        let ok = unsafe {
            CryptUnprotectData(&entrada, null_mut(), &entropia, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut salida)
        };
        if ok == 0 {
            return Err(anyhow!("{}", std::io::Error::last_os_error()));
        }
        let bytes = unsafe { std::slice::from_raw_parts(salida.pbData, salida.cbData as usize) }.to_vec();
        unsafe { LocalFree(salida.pbData as _) };
        String::from_utf8(bytes).map_err(|_| anyhow!("contraseña descifrada inválida"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_ida_y_vuelta() {
        let cifrada = dpapi::cifrar("Contraseña con ñ y 'comillas'").unwrap();
        assert!(!cifrada.contains("Contraseña"));
        assert_eq!(dpapi::descifrar(&cifrada).unwrap(), "Contraseña con ñ y 'comillas'");
        assert!(dpapi::descifrar("00ff").is_err());
    }

    #[test]
    fn guardar_y_leer_rutas_con_barras() {
        let mut cfg = Config::default();
        cfg.destino = r"D:\Mis Bases\Clientes".into();
        cfg.sql.servidor = r"SERVIDOR\MANTIS2019,1433".into();
        cfg.sql.autenticacion = TipoAuth::Sql;
        cfg.sql.usuario = "sa".into();
        cfg.sql.contrasenia_protegida = dpapi::cifrar("secreta").unwrap();
        let texto = toml::to_string_pretty(&cfg).unwrap();
        assert!(!texto.contains("secreta"));
        let leida: Config = toml::from_str(&texto).unwrap();
        assert_eq!(leida.destino, cfg.destino);
        assert_eq!(leida.sql.servidor, cfg.sql.servidor);
        match leida.conexion().unwrap().auth {
            crate::sql::Autenticacion::Sql { usuario, contrasenia } => {
                assert_eq!(usuario, "sa");
                assert_eq!(contrasenia, "secreta");
            }
            _ => panic!("esperaba auth SQL"),
        }
        println!("{texto}");
    }

    #[test]
    fn archivo_parcial_usa_valores_por_defecto() {
        let cfg: Config = toml::from_str("[sql]\nautenticacion = \"windows\"\n").unwrap();
        assert_eq!(cfg.destino, DESTINO_POR_DEFECTO);
        assert_eq!(cfg.sql.servidor, SERVIDOR_POR_DEFECTO);
    }

    #[test]
    fn ubica_desarrollo_a_partir_de_scripts() {
        let raiz = env::temp_dir().join(format!("mantis_desarrollo_{}", std::process::id()));
        let (real, otra) = (raiz.join("mantis.com.ar"), raiz.join("otra"));
        for d in [&real, &otra] {
            fs::create_dir_all(d.join("MantisNet.Databases")).unwrap();
            fs::create_dir_all(d.join(r"MantisWeb8.0\MantisWeb")).unwrap();
            fs::write(d.join("Mantis.sln"), "").unwrap();
            fs::write(d.join(r"MantisWeb8.0\MantisWeb\MantisWeb.csproj"), "").unwrap();
        }
        let texto = |p: PathBuf| p.to_string_lossy().into_owned();
        let mut cfg = Config { scripts: texto(real.join("MantisNet.Databases")), ..Config::default() };
        cfg.winforms.solucion = texto(raiz.join(r"no\Mantis.sln"));
        cfg.winforms.build = texto(raiz.join(r"no\build"));
        cfg.web.proyecto = texto(raiz.join(r"no\MantisWeb.csproj"));
        cfg.aplicar_herencia();
        assert_eq!(cfg.winforms.solucion, texto(real.join("Mantis.sln")));
        assert_eq!(cfg.winforms.build, texto(real.join("build")));
        assert_eq!(cfg.web.proyecto, texto(real.join(r"MantisWeb8.0\MantisWeb\MantisWeb.csproj")));

        // Una ruta configurada que existe no se toca, y si no hay nada en la otra carpeta tampoco
        cfg.scripts = texto(otra.join("MantisNet.Databases"));
        cfg.aplicar_herencia();
        assert_eq!(cfg.winforms.solucion, texto(real.join("Mantis.sln")));
        assert_eq!(cfg.web.proyecto, texto(real.join(r"MantisWeb8.0\MantisWeb\MantisWeb.csproj")));
        cfg.web.proyecto = texto(raiz.join("no.csproj"));
        cfg.scripts = texto(raiz.join(r"vacia\MantisNet.Databases"));
        cfg.aplicar_herencia();
        assert_eq!(cfg.web.proyecto, texto(raiz.join("no.csproj")));
        fs::remove_dir_all(&raiz).unwrap();
    }
}
