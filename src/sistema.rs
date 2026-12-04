//! O que as cenas mexem no sistema: luz noturna (hyprsunset), brilho da tela do notebook e dos monitores externos
//! (DDC/CI pelo ddcutil).

use serde::{Deserialize, Serialize};
use tokio::process::Command;

async fn rodar(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().await.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn rodando(nome: &str) -> bool {
    rodar("pgrep", &["-x", nome]).await.is_some()
}

pub async fn luz_noturna_ligada() -> bool {
    rodando("hyprsunset").await
}

pub async fn luz_noturna(ligar: bool) {
    let ligada = luz_noturna_ligada().await;
    if ligar && !ligada {
        let _ = Command::new("uwsm")
            .args(["app", "--", "hyprsunset", "-t", "4000"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    } else if !ligar && ligada {
        rodar("pkill", &["-x", "hyprsunset"]).await;
    }
    // a barra mostra o estado da luz noturna
    rodar("pkill", &["-RTMIN+9", "waybar"]).await;
}

/// Brilho da tela do notebook, em %.
pub async fn brilho_tela(pct: u8) {
    rodar("brightnessctl", &["-q", "set", &format!("{}%", pct.clamp(1, 100))]).await;
    // o script do sistema lembra o brilho entre reinícios
    rodar("sh", &["-c", "command -v brilho >/dev/null && brilho save"]).await;
}

pub async fn brilho_tela_atual() -> Option<u8> {
    let s = rodar("brightnessctl", &["-m"]).await?;
    s.split(',').nth(3)?.trim_end_matches('%').trim().parse().ok()
}

/// Um monitor externo que entende DDC/CI.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Monitor {
    pub barramento: u32,
    pub nome: String,
    pub brilho: Option<u8>,
}

/// Os monitores externos. A tela do notebook não entra: ela não fala DDC/CI.
pub async fn monitores() -> Vec<Monitor> {
    let Some(s) = rodar("ddcutil", &["detect", "--brief"]).await else { return vec![] };
    let mut out = Vec::new();
    let mut atual: Option<Monitor> = None;
    let mut notebook = false;
    for l in s.lines() {
        let l = l.trim();
        if l.starts_with("Display") || l.starts_with("Invalid display") {
            if let Some(m) = atual.take() {
                if !notebook {
                    out.push(m);
                }
            }
            notebook = false;
            if l.starts_with("Display") {
                atual = Some(Monitor::default());
            }
        } else if let Some(r) = l.strip_prefix("I2C bus:") {
            if let Some(m) = atual.as_mut() {
                m.barramento = r.trim().trim_start_matches("/dev/i2c-").parse().unwrap_or(0);
            }
        } else if let Some(r) = l.strip_prefix("Monitor:") {
            if let Some(m) = atual.as_mut() {
                m.nome = r.trim().split(':').filter(|p| !p.is_empty()).nth(1).unwrap_or(r.trim()).to_string();
            }
        } else if l.starts_with("DRM connector:") && l.contains("eDP") {
            notebook = true;
        }
    }
    if let Some(m) = atual {
        if !notebook {
            out.push(m);
        }
    }
    for m in &mut out {
        m.brilho = brilho_monitor(m.barramento).await;
    }
    out
}

async fn brilho_monitor(barramento: u32) -> Option<u8> {
    let s = rodar("ddcutil", &["--bus", &barramento.to_string(), "getvcp", "10", "--brief"]).await?;
    // "VCP 10 C 50 100": atual e máximo
    let c: Vec<&str> = s.split_whitespace().collect();
    let atual: f64 = c.get(3)?.parse().ok()?;
    let max: f64 = c.get(4)?.parse().ok()?;
    (max > 0.0).then(|| (atual * 100.0 / max).round() as u8)
}

pub async fn brilho_monitor_definir(barramento: u32, pct: u8) {
    rodar("ddcutil", &["--bus", &barramento.to_string(), "--noverify", "setvcp", "10", &pct.min(100).to_string()]).await;
}

/// Todos os monitores externos de uma vez.
pub async fn brilho_monitores(pct: u8) {
    for m in monitores().await {
        brilho_monitor_definir(m.barramento, pct).await;
    }
}
