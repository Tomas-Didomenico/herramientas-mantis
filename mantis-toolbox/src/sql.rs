//! Conexión al SQL Server local y restauración con barra de progreso.

use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use indicatif::{ProgressBar, ProgressStyle};
use tiberius::{AuthMethod, Client, Config, SqlBrowser};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

pub type Sql = Client<Compat<TcpStream>>;

fn es_equipo_local(host: &str) -> bool {
    let equipo = std::env::var("COMPUTERNAME").unwrap_or_default();
    matches!(host.to_ascii_lowercase().as_str(), "." | "(local)" | "" | "localhost" | "127.0.0.1")
        || host.eq_ignore_ascii_case(&equipo)
}

/// Puerto TCP de una instancia local leído del registro (no depende del servicio SQL Browser).
fn puerto_instancia_local(instancia: &str) -> Option<u16> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};
    use winreg::RegKey;
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let raiz = r"SOFTWARE\Microsoft\Microsoft SQL Server";
    let id: String = hklm
        .open_subkey_with_flags(format!(r"{raiz}\Instance Names\SQL"), KEY_READ | KEY_WOW64_64KEY)
        .ok()?
        .get_value(instancia)
        .ok()?;
    let ipall = hklm
        .open_subkey_with_flags(
            format!(r"{raiz}\{id}\MSSQLServer\SuperSocketNetLib\Tcp\IPAll"),
            KEY_READ | KEY_WOW64_64KEY,
        )
        .ok()?;
    ["TcpPort", "TcpDynamicPorts"].iter().find_map(|v| {
        ipall
            .get_value::<String, _>(v)
            .ok()
            .and_then(|p| p.split(',').next().and_then(|p| p.trim().parse::<u16>().ok()))
            .filter(|p| *p != 0)
    })
}

#[derive(Clone)]
pub enum Autenticacion {
    Windows,
    Sql { usuario: String, contrasenia: String },
}

/// Datos de conexión. `servidor` acepta "EQUIPO\INSTANCIA", "EQUIPO\INSTANCIA,PUERTO", "EQUIPO,PUERTO" o "EQUIPO".
#[derive(Clone)]
pub struct Conexion {
    pub servidor: String,
    pub auth: Autenticacion,
}

impl std::fmt::Display for Conexion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.servidor)
    }
}

impl Conexion {
    pub fn describir_auth(&self) -> String {
        match &self.auth {
            Autenticacion::Windows => "autenticación de Windows".into(),
            Autenticacion::Sql { usuario, .. } => format!("usuario SQL '{usuario}'"),
        }
    }
}

pub async fn conectar(cx: &Conexion) -> Result<Sql> {
    let servidor = cx.servidor.as_str();
    let (base, puerto) = match servidor.rsplit_once(',') {
        Some((b, p)) => (b, Some(p.trim().parse::<u16>().context("Puerto inválido en el nombre del servidor")?)),
        None => (servidor, None),
    };
    let (host, instancia) = match base.split_once('\\') {
        Some((h, i)) => (h, Some(i)),
        None => (base, None),
    };
    let local = es_equipo_local(host);
    let host = if local { "localhost" } else { host };
    let puerto = puerto.or_else(|| instancia.filter(|_| local).and_then(puerto_instancia_local));

    let mut cfg = Config::new();
    cfg.host(host);
    match (puerto, instancia) {
        (Some(p), _) => cfg.port(p),
        (None, Some(i)) => cfg.instance_name(i), // último recurso: SQL Server Browser
        (None, None) => {}
    }
    match &cx.auth {
        Autenticacion::Windows => cfg.authentication(AuthMethod::Integrated),
        Autenticacion::Sql { usuario, contrasenia } => {
            cfg.authentication(AuthMethod::sql_server(usuario, contrasenia))
        }
    }
    cfg.trust_cert();
    cfg.database("master");
    cfg.application_name("Mantis Toolbox");

    let tcp = tokio::time::timeout(Duration::from_secs(15), TcpStream::connect_named(&cfg))
        .await
        .map_err(|_| anyhow!("Tiempo de espera agotado conectando a {servidor}"))?
        .with_context(|| {
            format!(
                "No se pudo conectar a {servidor}. Verificá que el servicio de SQL Server esté iniciado y con TCP/IP habilitado \
                 (o indicá el puerto: --servidor \"EQUIPO\\INSTANCIA,1433\")."
            )
        })?;
    tcp.set_nodelay(true)?;

    Client::connect(cfg, tcp.compat_write()).await.map_err(|e| {
        let detalle = explicar_error(e);
        anyhow!(
            "No se pudo iniciar sesión en {servidor} con {}: {detalle}\n      → Revisá el tipo de conexión y las credenciales en el menú Configuración.",
            cx.describir_auth()
        )
    })
}

pub fn texto(s: &str) -> String {
    format!("N'{}'", s.replace('\'', "''"))
}

pub fn ident(s: &str) -> String {
    format!("[{}]", s.replace(']', "]]"))
}

pub async fn existe_base(c: &mut Sql, base: &str) -> Result<bool> {
    let fila = c
        .query("SELECT CAST(CASE WHEN DB_ID(@P1) IS NULL THEN 0 ELSE 1 END AS int)", &[&base])
        .await?
        .into_row()
        .await?;
    Ok(fila.and_then(|f| f.try_get::<i32, _>(0).ok().flatten()) == Some(1))
}

/// `false` también si la base no existe. Una restauración interrumpida la deja en RESTORING.
async fn esta_online(c: &mut Sql, base: &str) -> Result<bool> {
    let fila = c
        .query("SELECT CAST(state AS int) FROM sys.databases WHERE name = @P1", &[&base])
        .await?
        .into_row()
        .await?;
    Ok(fila.and_then(|f| f.get::<i32, _>(0)) == Some(0))
}

pub async fn version_servidor(c: &mut Sql) -> Result<String> {
    let fila = c
        .simple_query("SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)) + ' ' + CAST(SERVERPROPERTY('Edition') AS nvarchar(128))")
        .await?
        .into_row()
        .await?;
    Ok(fila
        .and_then(|f| f.get::<&str, _>(0).map(str::to_owned))
        .unwrap_or_default())
}

/// Cuenta con la que corre el servicio de SQL Server (para darle permiso de lectura a la carpeta).
pub async fn cuenta_servicio(c: &mut Sql) -> Result<Option<String>> {
    let fila = c
        .simple_query("SELECT TOP 1 service_account FROM sys.dm_server_services WHERE servicename LIKE 'SQL Server (%'")
        .await?
        .into_row()
        .await?;
    Ok(fila.and_then(|f| f.get::<&str, _>(0).map(str::to_owned)))
}

/// Nombre de la base de la que se hizo el backup (RESTORE HEADERONLY → DatabaseName).
pub async fn base_en_backup(c: &mut Sql, backup: &Path) -> Result<Option<String>> {
    let sql = format!("RESTORE HEADERONLY FROM DISK = {}", texto(&backup.to_string_lossy()));
    let filas = c
        .simple_query(sql)
        .await
        .map_err(explicar_error)?
        .into_first_result()
        .await
        .map_err(explicar_error)?;
    Ok(filas
        .last()
        .and_then(|f| f.try_get::<&str, _>("DatabaseName").ok().flatten().map(str::to_owned)))
}

struct ArchivoBackup {
    logico: String,
    tipo: String,
}

struct Rutas {
    datos: String,
    log: String,
}

async fn rutas_por_defecto(c: &mut Sql) -> Result<Rutas> {
    let fila = c
        .simple_query(
            "SELECT CAST(SERVERPROPERTY('InstanceDefaultDataPath') AS nvarchar(4000)), \
                    CAST(SERVERPROPERTY('InstanceDefaultLogPath') AS nvarchar(4000))",
        )
        .await?
        .into_row()
        .await?
        .context("No se pudo leer la carpeta de datos del servidor")?;
    let datos = fila.get::<&str, _>(0).unwrap_or_default().to_owned();
    let log = fila.get::<&str, _>(1).map(str::to_owned).unwrap_or_else(|| datos.clone());
    if datos.is_empty() {
        bail!("El servidor no informa la carpeta de datos por defecto (InstanceDefaultDataPath)");
    }
    Ok(Rutas { datos, log })
}

async fn archivos_del_backup(c: &mut Sql, backup: &Path) -> Result<Vec<ArchivoBackup>> {
    let sql = format!("RESTORE FILELISTONLY FROM DISK = {}", texto(&backup.to_string_lossy()));
    let filas = c
        .simple_query(sql)
        .await
        .map_err(explicar_error)?
        .into_first_result()
        .await
        .map_err(explicar_error)?;
    let archivos: Vec<_> = filas
        .iter()
        .map(|f| ArchivoBackup {
            logico: f.get::<&str, _>("LogicalName").unwrap_or_default().to_owned(),
            tipo: f.get::<&str, _>("Type").unwrap_or("D").trim().to_uppercase(),
        })
        .collect();
    if archivos.is_empty() {
        bail!("El backup {} no contiene archivos de base de datos", backup.display());
    }
    Ok(archivos)
}

/// Archivos físicos actuales de la base (si existe), separados en datos y log.
async fn archivos_actuales(c: &mut Sql, base: &str) -> Result<(Vec<String>, Vec<String>)> {
    let filas = c
        .query(
            "SELECT type_desc, physical_name FROM sys.master_files WHERE database_id = DB_ID(@P1) ORDER BY file_id",
            &[&base],
        )
        .await?
        .into_first_result()
        .await?;
    let mut datos = vec![];
    let mut logs = vec![];
    for f in filas {
        let tipo = f.get::<&str, _>(0).unwrap_or_default();
        let ruta = f.get::<&str, _>(1).unwrap_or_default().to_owned();
        match tipo {
            "ROWS" => datos.push(ruta),
            "LOG" => logs.push(ruta),
            _ => {}
        }
    }
    Ok((datos, logs))
}

fn unir(carpeta: &str, archivo: &str) -> String {
    if carpeta.ends_with('\\') {
        format!("{carpeta}{archivo}")
    } else {
        format!("{carpeta}\\{archivo}")
    }
}

/// Restaura `backup` sobre la base `base` (reemplazándola si existe) mostrando el avance.
/// `servidor` se usa para abrir una segunda conexión que consulta el porcentaje.
pub async fn restaurar(servidor: &Conexion, backup: &Path, base: &str) -> Result<()> {
    let mut c = conectar(servidor).await?;

    let archivos = archivos_del_backup(&mut c, backup).await?;
    let rutas = rutas_por_defecto(&mut c).await?;
    let existia = existe_base(&mut c, base).await?;
    let (datos_actuales, logs_actuales) = if existia {
        archivos_actuales(&mut c, base).await?
    } else {
        (vec![], vec![])
    };

    // Armar los MOVE: si la base existe se reutilizan sus archivos; si no, carpeta por defecto.
    let (mut i_datos, mut i_log) = (0usize, 0usize);
    let mut moves = Vec::new();
    for a in &archivos {
        let destino = match a.tipo.as_str() {
            "L" => {
                let r = logs_actuales.get(i_log).cloned().unwrap_or_else(|| {
                    let sufijo = if i_log == 0 { String::new() } else { format!("_{i_log}") };
                    unir(&rutas.log, &format!("{base}_log{sufijo}.ldf"))
                });
                i_log += 1;
                r
            }
            "D" => {
                let r = datos_actuales.get(i_datos).cloned().unwrap_or_else(|| {
                    if i_datos == 0 {
                        unir(&rutas.datos, &format!("{base}.mdf"))
                    } else {
                        unir(&rutas.datos, &format!("{base}_{i_datos}.ndf"))
                    }
                });
                i_datos += 1;
                r
            }
            // Fulltext / filestream: carpeta propia dentro de la de datos
            _ => unir(&rutas.datos, &format!("{base}_{}", a.logico)),
        };
        moves.push(format!("MOVE {} TO {}", texto(&a.logico), texto(&destino)));
    }

    // Echar a los usuarios conectados para poder reemplazar la base. Si no está online (por ejemplo,
    // RESTORING por una restauración cortada) no hay conexiones y SQL Server rechaza el ALTER.
    let desconectar = esta_online(&mut c, base).await?;
    if desconectar {
        c.simple_query(format!(
            "ALTER DATABASE {} SET SINGLE_USER WITH ROLLBACK IMMEDIATE",
            ident(base)
        ))
        .await
        .map_err(explicar_error)?
        .into_results()
        .await
        .map_err(explicar_error)?;
    }

    let spid: i16 = c
        .simple_query("SELECT CAST(@@SPID AS smallint)")
        .await?
        .into_row()
        .await?
        .and_then(|f| f.get::<i16, _>(0))
        .context("No se pudo obtener el id de sesión")?;

    let sql = format!(
        "RESTORE DATABASE {} FROM DISK = {} WITH REPLACE, RECOVERY, STATS = 1, {}",
        ident(base),
        texto(&backup.to_string_lossy()),
        moves.join(", ")
    );

    let restauracion = tokio::spawn(async move {
        let r = async {
            c.simple_query(sql).await?.into_results().await?;
            Ok::<_, tiberius::error::Error>(())
        }
        .await;
        (c, r)
    });

    // Barra de progreso: consultar percent_complete desde otra conexión
    let pb = ProgressBar::new(1000);
    pb.set_style(
        ProgressStyle::with_template(
            "  {msg:<10} {spinner:.green} [{bar:40.green/white}] {percent:>3}%  transcurrido {elapsed_precise}  ETA {eta}",
        )
        .unwrap()
        .progress_chars("█▓░"),
    );
    pb.set_message("Restaurando");
    pb.enable_steady_tick(Duration::from_millis(100));

    let mut monitor = conectar(servidor).await.ok();
    while !restauracion.is_finished() {
        if let Some(m) = monitor.as_mut() {
            let pct = async {
                m.query(
                    "SELECT percent_complete FROM sys.dm_exec_requests WHERE session_id = @P1",
                    &[&spid],
                )
                .await?
                .into_row()
                .await
            }
            .await;
            match pct {
                Ok(Some(f)) => {
                    if let Some(p) = f.get::<f32, _>(0) {
                        pb.set_position((p * 10.0) as u64);
                    }
                }
                Ok(None) => {}
                Err(_) => monitor = None, // sin monitor seguimos con el spinner
            }
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    let (mut c, resultado) = restauracion.await.context("La tarea de restauración terminó inesperadamente")?;

    if let Err(e) = resultado {
        pb.abandon_with_message("Error");
        // Intentar dejar la base accesible si quedó en modo usuario único
        if desconectar {
            if let Ok(s) = c
                .simple_query(format!("IF DB_ID({0}) IS NOT NULL ALTER DATABASE {1} SET MULTI_USER", texto(base), ident(base)))
                .await
            {
                let _ = s.into_results().await;
            }
        }
        return Err(explicar_error(e));
    }

    pb.set_position(1000);
    pb.finish_with_message("Restaurada");

    // La base restaurada conserva el modo de acceso del origen: asegurar multiusuario
    if let Ok(s) = c
        .simple_query(format!("ALTER DATABASE {} SET MULTI_USER", ident(base)))
        .await
    {
        let _ = s.into_results().await;
    }
    Ok(())
}

/// Traduce los errores más comunes de RESTORE a mensajes entendibles.
pub fn explicar_error(e: tiberius::error::Error) -> anyhow::Error {
    if let tiberius::error::Error::Server(t) = &e {
        let ayuda = match t.code() {
            3201 | 3203 => Some("SQL Server no puede leer el archivo. Verificá que la cuenta del servicio de SQL tenga permiso de lectura sobre la carpeta local de backups (si el SQL está en otro equipo, la carpeta tiene que ser accesible desde ese servidor)."),
            18456 => Some("Usuario o contraseña incorrectos, o el servidor no acepta ese tipo de inicio de sesión (autenticación SQL deshabilitada)."),
            18452 => Some("El servidor no acepta este usuario de Windows: probá con autenticación SQL en el menú Configuración."),
            262 | 3110 | 5011 => Some("El usuario no tiene permisos suficientes: para restaurar hace falta un login con rol sysadmin o dbcreator."),
            3101 => Some("La base está en uso. Cerrá Mantis, SSMS u otras conexiones a esa base y volvé a intentar."),
            3169 => Some("El backup fue hecho con una versión de SQL Server más nueva que la instalada localmente."),
            3241 | 3242 | 3013 => Some("El archivo no parece un backup válido o está dañado / incompleto. Probá con otro backup."),
            3257 | 1105 | 1101 => Some("No hay suficiente espacio en disco para restaurar la base."),
            5133 | 5120 | 3156 | 3634 => Some("SQL Server no puede crear los archivos .mdf/.ldf en la carpeta de datos (ruta inexistente o sin permisos)."),
            _ => None,
        };
        let base = format!("SQL Server [{}]: {}", t.code(), t.message());
        return match ayuda {
            Some(a) => anyhow!("{base}\n      → {a}"),
            None => anyhow!(base),
        };
    }
    anyhow!(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapa_textos_e_identificadores() {
        assert_eq!(texto("O'Higgins"), "N'O''Higgins'");
        assert_eq!(ident("a]b"), "[a]]b]");
    }

    async fn correr(c: &mut Sql, sql: String) -> Result<()> {
        c.simple_query(sql).await.map_err(explicar_error)?.into_results().await.map_err(explicar_error)?;
        Ok(())
    }

    /// Crea y borra una base propia. Correr con: cargo test -- --ignored
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "necesita un SQL Server local (MANTIS_SQL_SERVER o .\\MANTIS2019) con permiso para crear bases"]
    async fn restaura_sobre_una_base_nueva_online_o_a_medio_restaurar() {
        let cx = Conexion {
            servidor: std::env::var("MANTIS_SQL_SERVER").unwrap_or_else(|_| r".\MANTIS2019".into()),
            auth: Autenticacion::Windows,
        };
        let base = format!("ToolboxTest_{}", std::process::id());
        let t = tempfile::tempdir().unwrap();
        let bck = t.path().join("prueba.bck");
        let mut c = conectar(&cx).await.unwrap();
        // El servicio de SQL escribe y lee el backup con su propia cuenta
        let cuenta = cuenta_servicio(&mut c).await.unwrap().unwrap();
        let permiso = std::process::Command::new("icacls").arg(t.path()).arg("/grant").arg(format!("{cuenta}:(OI)(CI)M")).output().unwrap();
        assert!(permiso.status.success());

        let r: Result<()> = async {
            let (b, disco) = (ident(&base), texto(&bck.to_string_lossy()));
            correr(&mut c, format!("CREATE DATABASE {b}")).await?;
            correr(&mut c, format!("BACKUP DATABASE {b} TO DISK = {disco}")).await?;
            restaurar(&cx, &bck, &base).await.context("sobre la base online")?;
            anyhow::ensure!(esta_online(&mut c, &base).await?);

            correr(&mut c, format!("RESTORE DATABASE {b} FROM DISK = {disco} WITH REPLACE, NORECOVERY")).await?;
            anyhow::ensure!(existe_base(&mut c, &base).await? && !esta_online(&mut c, &base).await?);
            anyhow::ensure!(
                correr(&mut c, format!("ALTER DATABASE {b} SET SINGLE_USER WITH ROLLBACK IMMEDIATE")).await.is_err(),
                "en RESTORING el ALTER tiene que fallar: si no, el control de esta_online sobra"
            );
            restaurar(&cx, &bck, &base).await.context("sobre la base en RESTORING")?;
            anyhow::ensure!(esta_online(&mut c, &base).await?);

            correr(&mut c, format!("DROP DATABASE {b}")).await?;
            restaurar(&cx, &bck, &base).await.context("como base nueva")
        }
        .await;
        let borrada = correr(&mut c, format!("IF DB_ID({}) IS NOT NULL DROP DATABASE {}", texto(&base), ident(&base))).await;
        r.unwrap();
        borrada.unwrap();
    }
}
