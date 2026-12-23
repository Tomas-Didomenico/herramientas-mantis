//! Actualizar las bases del servidor con los scripts acumulados y listar su versión.

use std::time::Instant;

use anyhow::{bail, Context, Result};
use console::style;
use dialoguer::{theme::ColorfulTheme, FuzzySelect, Select};

use crate::consola::{aviso, confirmar, humano, info, ok, sin_preguntar, titulo};
use crate::opciones::{Alcance, Opciones};
use crate::sql::Conexion;
use crate::{actualizar, sql};

/// "Mantis_ContAgro_0047_0002" → "Mantis_Comun_0047" (mismo criterio que Mantis: caracteres 16..20).
pub fn comun_de_contagro(contagro: &str) -> Option<String> {
    let cliente = contagro.get(16..20)?;
    cliente
        .chars()
        .all(|c| c.is_ascii_digit())
        .then(|| format!("Mantis_Comun_{cliente}"))
}

/// Ejecuta los scripts sobre las bases indicadas (Comun primero) y recrea las vistas de la Comun
/// en cada ContAgro. Con `vistas_siempre = false` solo las recrea si la ContAgro o su Comun se actualizaron.
/// `contagros_solo_vistas`: ContAgro a las que no se les corre el script pero sí se les recrean
/// las vistas si su Comun se actualizó (caso "actualizar una sola Comun").
/// Devuelve la lista de bases con error.
pub async fn actualizar_bases(
    servidor: &Conexion,
    comunes: &[String],
    contagros: &[String],
    contagros_solo_vistas: &[String],
    script_comun: &Option<actualizar::Script>,
    script_contagro: &Option<actualizar::Script>,
    vistas_siempre: bool,
) -> Result<Vec<String>> {
    use actualizar::{ResultadoScript, TipoScript};

    let mut errores = Vec::new();
    let mut actualizadas: Vec<String> = Vec::new();
    let pasos = [
        (comunes, script_comun, TipoScript::Comun),
        (contagros, script_contagro, TipoScript::ContAgro),
    ];
    for (bases, script, tipo) in pasos {
        let Some(script) = script else { continue };
        for base in bases {
            titulo(&format!(
                "Actualizando {base} con {} (v{})",
                script.ruta.file_name().unwrap_or_default().to_string_lossy(),
                script.version
            ));
            let t0 = Instant::now();
            match actualizar::ejecutar_script(servidor, base, script, tipo).await {
                Ok(ResultadoScript::AlDia(v)) => {
                    ok(format!("{} ya está en la versión {v}: se saltea", style(base).bold()));
                }
                Ok(ResultadoScript::Actualizada { antes, despues }) if !actualizar::version_alcanzada(despues, script) => {
                    println!(
                        "  {} {}",
                        style("✖").red().bold(),
                        style(format!(
                            "El script terminó sin errores, pero {base} quedó en la versión {} y se esperaba la {} (antes: {antes})",
                            despues.map_or("?".to_string(), |n| n.to_string()),
                            script.version
                        ))
                        .red()
                    );
                    errores.push(base.clone());
                    actualizadas.push(base.clone()); // el script corrió: las vistas se recrean igual
                }
                Ok(ResultadoScript::Actualizada { antes, despues }) => {
                    ok(format!(
                        "{} actualizada: versión {} → {} ({})",
                        style(base).bold(),
                        antes,
                        style(despues.map_or("?".to_string(), |n| n.to_string())).bold(),
                        humano(t0.elapsed().as_secs())
                    ));
                    actualizadas.push(base.clone());
                }
                Err(e) => {
                    println!("  {} {}", style("✖").red().bold(), style(format!("{e:#}")).red());
                    errores.push(base.clone());
                }
            }
        }
    }

    // Vistas de la Comun dentro de cada ContAgro (lo que hace Mantis después de actualizar)
    let mut c = sql::conectar(servidor).await?;
    let mut titulo_mostrado = false;
    let actualizada = |b: &str| actualizadas.iter().any(|a| a.eq_ignore_ascii_case(b));
    for base_ca in contagros.iter().chain(contagros_solo_vistas) {
        let Some(comun) = comun_de_contagro(base_ca) else {
            aviso(format!("No se reconoce el número de cliente en {base_ca}: no se recrean sus vistas."));
            continue;
        };
        let corresponde = vistas_siempre || actualizada(base_ca) || actualizada(&comun);
        if !corresponde {
            continue;
        }
        if !titulo_mostrado {
            titulo("Vistas de la Comun en la ContAgro");
            titulo_mostrado = true;
        }
        if !sql::existe_base(&mut c, &comun).await? {
            aviso(format!("No existe {comun} en el servidor: no se crearon las vistas en {base_ca}."));
            continue;
        }
        match actualizar::crear_vistas_comun(servidor, &comun, base_ca).await {
            Ok(n) => ok(format!("{n} vistas recreadas en {base_ca}")),
            Err(e) => {
                println!(
                    "  {} No se pudieron crear las vistas en {base_ca}: {}",
                    style("✖").red().bold(),
                    style(format!("{e:#}")).red()
                );
                errores.push(format!("vistas de {base_ca}"));
            }
        }
    }
    Ok(errores)
}

/// Número de cliente de una base: Mantis_Comun_NNNN / Mantis_ContAgro_NNNN_EEEE.
fn cliente_de_base(base: &str) -> Option<String> {
    let minus = base.to_ascii_lowercase();
    let n = if minus.starts_with("mantis_comun_") {
        base.get(13..17)?
    } else if minus.starts_with("mantis_contagro_") {
        base.get(16..20)?
    } else {
        return None;
    };
    n.chars().all(|c| c.is_ascii_digit()).then(|| n.to_string())
}

/// Una base del servidor con su versión actual.
struct BaseServidor {
    nombre: String,
    tipo: actualizar::TipoScript,
    version: Option<i64>,
    cliente: Option<String>,
}

impl BaseServidor {
    fn script<'a>(
        &self,
        comun: &'a Option<actualizar::Script>,
        contagro: &'a Option<actualizar::Script>,
    ) -> &'a Option<actualizar::Script> {
        match self.tipo {
            actualizar::TipoScript::Comun => comun,
            actualizar::TipoScript::ContAgro => contagro,
        }
    }

    fn pendiente(&self, sc: &Option<actualizar::Script>, sa: &Option<actualizar::Script>) -> bool {
        matches!((self.version, self.script(sc, sa)), (Some(v), Some(s)) if v < s.version as i64)
    }

    /// Estado en texto plano (para listas de selección).
    fn estado(&self, sc: &Option<actualizar::Script>, sa: &Option<actualizar::Script>) -> String {
        match (self.version, self.script(sc, sa)) {
            (None, _) => "sin tabla de versión".into(),
            (Some(v), Some(s)) if v < s.version as i64 => format!("v{v} → v{}", s.version),
            (Some(v), Some(_)) => format!("v{v} al día"),
            (Some(v), None) => format!("v{v} (sin script)"),
        }
    }

    /// Estado con color (para el resumen).
    fn estado_color(&self, sc: &Option<actualizar::Script>, sa: &Option<actualizar::Script>) -> String {
        let texto = self.estado(sc, sa);
        match (self.version, self.pendiente(sc, sa)) {
            (None, _) => style(texto).red().to_string(),
            (_, true) => style(texto).yellow().bold().to_string(),
            _ if texto.contains("al día") => style(texto).green().to_string(),
            _ => style(texto).dim().to_string(),
        }
    }
}

/// Lee todas las bases Mantis del servidor con su versión (Comun primero).
async fn inventario_bases(servidor: &Conexion) -> Result<Vec<BaseServidor>> {
    use actualizar::TipoScript;
    let mut c = sql::conectar(servidor).await?;
    let mut bases = Vec::new();
    for tipo in [TipoScript::Comun, TipoScript::ContAgro] {
        for nombre in actualizar::listar_bases(&mut c, tipo).await? {
            let version = actualizar::version_base(&mut c, &nombre, tipo).await;
            let cliente = cliente_de_base(&nombre);
            bases.push(BaseServidor { nombre, tipo, version, cliente });
        }
    }
    if bases.is_empty() {
        bail!("No se encontraron bases Mantis_Comun_* ni Mantis_ContAgro_* en {servidor}");
    }
    Ok(bases)
}

/// Lista de clientes que tienen bases en el servidor y deja elegir uno.
fn elegir_cliente(
    bases: &[BaseServidor],
    sc: &Option<actualizar::Script>,
    sa: &Option<actualizar::Script>,
) -> Result<String> {
    use std::collections::BTreeMap;
    let mut clientes: BTreeMap<&str, Vec<&BaseServidor>> = BTreeMap::new();
    for b in bases {
        if let Some(c) = &b.cliente {
            clientes.entry(c.as_str()).or_default().push(b);
        }
    }
    if clientes.is_empty() {
        bail!("No hay bases con número de cliente reconocible en el servidor");
    }
    let items: Vec<String> = clientes
        .iter()
        .map(|(cliente, bs)| {
            let n_comun = bs.iter().filter(|b| matches!(b.tipo, actualizar::TipoScript::Comun)).count();
            let n_ca = bs.len() - n_comun;
            let pend = bs.iter().filter(|b| b.pendiente(sc, sa)).count();
            let estado = if pend == 0 { "al día".to_string() } else { format!("{pend} para actualizar") };
            format!(
                "Cliente {cliente}   {n_comun} Comun + {n_ca} ContAgro   ({estado})"
            )
        })
        .collect();
    sin_preguntar(|| format!("Falta el cliente: --actualizar-cliente N. Clientes con bases: {}", clientes.keys().copied().collect::<Vec<_>>().join(", ")))?;
    let i = FuzzySelect::with_theme(&ColorfulTheme::default())
        .with_prompt("¿Qué cliente? (escribí para filtrar, ej: 0047)")
        .items(&items)
        .default(0)
        .interact()?;
    Ok(clientes.keys().nth(i).unwrap().to_string())
}

/// `--listar`: bases del servidor con su versión y si tienen actualización pendiente. No modifica nada.
pub async fn listar_bases(opt: &Opciones, sc: &Option<actualizar::Script>, sa: &Option<actualizar::Script>) -> Result<()> {
    titulo(&format!("Bases de {}", opt.servidor));
    let bases = inventario_bases(&opt.servidor).await?;
    for b in &bases {
        info(format!("{:<32} {}", b.nombre, b.estado_color(sc, sa)));
    }
    let pendientes = bases.iter().filter(|b| b.pendiente(sc, sa)).count();
    println!();
    ok(format!("{} base(s); {pendientes} para actualizar", bases.len()));
    Ok(())
}

/// Menú "Actualizar": todas las bases, las de un cliente o una sola.
pub async fn modo_actualizar(
    opt: &Opciones,
    alcance: Alcance,
    script_comun: &Option<actualizar::Script>,
    script_contagro: &Option<actualizar::Script>,
) -> Result<()> {
    use actualizar::TipoScript;
    let tema = ColorfulTheme::default();
    let (sc, sa) = (script_comun, script_contagro);

    if sc.is_none() && sa.is_none() {
        bail!("No hay scripts de actualización para ejecutar (revisá la carpeta de scripts en Configuración).");
    }

    titulo("Bases del servidor");
    let bases = inventario_bases(&opt.servidor).await?;

    let lista_clientes = || {
        let v: std::collections::BTreeSet<&str> = bases.iter().filter_map(|b| b.cliente.as_deref()).collect();
        v.into_iter().collect::<Vec<_>>().join(", ")
    };

    // ── Elegir qué bases ──────────────────────────────────────────────────
    let (seleccion, titulo_sel): (Vec<&BaseServidor>, String) = match &alcance {
        Alcance::Todas => (bases.iter().collect(), "todas las bases del servidor".into()),
        Alcance::Cliente(cliente) => {
            let cliente = match cliente {
                Some(c) => c.clone(),
                None => elegir_cliente(&bases, sc, sa)?,
            };
            let sel: Vec<_> = bases.iter().filter(|b| b.cliente.as_deref() == Some(cliente.as_str())).collect();
            if sel.is_empty() {
                bail!("El cliente {cliente} no tiene bases en {}. Clientes con bases: {}", opt.servidor, lista_clientes());
            }
            (sel, format!("las bases del cliente {cliente}"))
        }
        Alcance::Base(Some(nombre)) => {
            let b = bases
                .iter()
                .find(|b| b.nombre.eq_ignore_ascii_case(nombre.trim()))
                .with_context(|| {
                    format!(
                        "No existe la base {nombre} en {} (o no está online). Bases disponibles: {}",
                        opt.servidor,
                        bases.iter().map(|b| b.nombre.as_str()).collect::<Vec<_>>().join(", ")
                    )
                })?;
            (vec![b], b.nombre.clone())
        }
        Alcance::Base(None) => {
            sin_preguntar(|| format!("Falta la base: --base NOMBRE. Bases: {}", bases.iter().map(|b| b.nombre.as_str()).collect::<Vec<_>>().join(", ")))?;
            let cliente = elegir_cliente(&bases, sc, sa)?;
            let del_cliente: Vec<&BaseServidor> =
                bases.iter().filter(|b| b.cliente.as_deref() == Some(cliente.as_str())).collect();
            let items: Vec<String> = del_cliente
                .iter()
                .map(|b| format!("{:<32} {}", b.nombre, b.estado(sc, sa)))
                .collect();
            let i = Select::with_theme(&tema)
                .with_prompt(format!("¿Qué base del cliente {cliente}?"))
                .items(&items)
                .default(0)
                .interact()?;
            (vec![del_cliente[i]], del_cliente[i].nombre.clone())
        }
    };

    // ── Resumen ───────────────────────────────────────────────────────────
    for b in &seleccion {
        info(format!("{:<32} {}", b.nombre, b.estado_color(sc, sa)));
    }
    let pendientes = seleccion.iter().filter(|b| b.pendiente(sc, sa)).count();
    println!();
    if pendientes == 0 {
        ok(format!("Está todo al día ({titulo_sel}). No hay nada para actualizar."));
        return Ok(());
    }

    let comunes: Vec<String> = seleccion
        .iter()
        .filter(|b| matches!(b.tipo, TipoScript::Comun))
        .map(|b| b.nombre.clone())
        .collect();
    let contagros: Vec<String> = seleccion
        .iter()
        .filter(|b| matches!(b.tipo, TipoScript::ContAgro))
        .map(|b| b.nombre.clone())
        .collect();
    // Si se actualiza una Comun sin sus ContAgro (caso "una sola base"), igual hay que
    // recrearles las vistas para que vean las tablas nuevas de la Comun.
    let solo_vistas: Vec<String> = bases
        .iter()
        .filter(|b| matches!(b.tipo, TipoScript::ContAgro))
        .filter(|b| !contagros.iter().any(|c| c.eq_ignore_ascii_case(&b.nombre)))
        .filter(|b| {
            comun_de_contagro(&b.nombre)
                .is_some_and(|cm| comunes.iter().any(|c| c.eq_ignore_ascii_case(&cm)))
        })
        .map(|b| b.nombre.clone())
        .collect();

    if seleccion.len() > 1 {
        info(format!("{pendientes} de {} base(s) para actualizar; las que están al día se saltean.", seleccion.len()));
    }
    if !solo_vistas.is_empty() {
        info(format!("Luego se recrean las vistas de la Comun en: {}", solo_vistas.join(", ")));
    }
    if !opt.sin_confirmar && !confirmar(&format!("¿Actualizar {titulo_sel}?"))? {
        aviso("Operación cancelada por el usuario.");
        return Ok(());
    }

    let inicio = Instant::now();
    let errores = actualizar_bases(&opt.servidor, &comunes, &contagros, &solo_vistas, sc, sa, false).await?;

    println!();
    if errores.is_empty() {
        println!(
            "{} {}",
            style("✔ LISTO").green().bold().reverse(),
            style(format!("Actualización terminada ({titulo_sel}) en {}", humano(inicio.elapsed().as_secs())))
                .green()
                .bold()
        );
        Ok(())
    } else {
        bail!("Terminó con errores en: {}", errores.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cliente_y_comun_segun_el_nombre_de_la_base() {
        assert_eq!(comun_de_contagro("Mantis_ContAgro_0047_0002").as_deref(), Some("Mantis_Comun_0047"));
        assert_eq!(comun_de_contagro("Mantis_ContAgro_prueba"), None);
        assert_eq!(cliente_de_base("MANTIS_COMUN_0047").as_deref(), Some("0047"));
        assert_eq!(cliente_de_base("Mantis_ContAgro_0170_0004").as_deref(), Some("0170"));
        assert_eq!(cliente_de_base("Mantis_Comun_xx"), None);
        assert_eq!(cliente_de_base("Otra_0047"), None);
    }

    #[test]
    fn estado_de_una_base_segun_su_version() {
        let script = Some(actualizar::Script { ruta: Default::default(), version: 59 });
        let base = |version| BaseServidor { nombre: "x".into(), tipo: actualizar::TipoScript::Comun, version, cliente: None };
        assert!(base(Some(58)).pendiente(&script, &None));
        assert_eq!(base(Some(58)).estado(&script, &None), "v58 → v59");
        assert!(!base(Some(59)).pendiente(&script, &None) && !base(None).pendiente(&script, &None));
        assert!(!base(Some(58)).pendiente(&None, &script)); // el script de ContAgro no aplica a una Comun
    }
}
