//! Jogo em foco: ouve os eventos do Hyprland para o modo automático da emulação de controle.
//!
//! Guarda as janelas usadas recentemente (para o painel oferecer "usar neste jogo") e qual jogo com regra está
//! aberto. A regra vale enquanto houver uma janela daquele jogo aberta, mesmo sem foco (trocar o controle no meio
//! da partida, só por dar Alt+Tab, faria o jogo perder o controle).

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncBufReadExt;
use tokio::sync::RwLock;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Janela {
    pub classe: String,
    pub titulo: String,
}

#[derive(Debug, Clone, Default)]
pub struct Estado {
    /// mais recente primeiro
    pub recentes: Vec<Janela>,
    /// classe em foco agora
    pub foco: String,
    /// classes abertas agora
    pub abertas: Vec<String>,
}

/// Janelas que nunca são jogos.
fn ignorar(classe: &str) -> bool {
    const FORA: [&str; 12] = [
        "float.tui", "kitty", "org.gnome.Nautilus", "firefox", "google-chrome", "chromium", "code", "steam",
        "org.pulseaudio.pavucontrol", "rofi", "localsend", "com.gabm.satty",
    ];
    classe.is_empty() || FORA.iter().any(|f| f.eq_ignore_ascii_case(classe))
}

fn socket_eventos() -> Option<PathBuf> {
    let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("hypr");
    if let Some(sig) = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
        return Some(run.join(sig).join(".socket2.sock"));
    }
    // serviço iniciado sem a variável: usa a instância mais recente
    let mut dirs: Vec<_> = std::fs::read_dir(&run).ok()?.flatten().filter(|e| e.path().join(".socket2.sock").exists()).collect();
    dirs.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
    dirs.last().map(|e| e.path().join(".socket2.sock"))
}

/// Classes de todas as janelas abertas.
async fn abertas() -> Vec<String> {
    let Ok(out) = tokio::process::Command::new("hyprctl").args(["clients", "-j"]).output().await else { return vec![] };
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    v.as_array()
        .map(|a| a.iter().filter_map(|c| c["class"].as_str().map(String::from)).collect())
        .unwrap_or_default()
}

#[derive(Clone, Default)]
pub struct Vigia {
    pub estado: Arc<RwLock<Estado>>,
}

impl Vigia {
    pub async fn estado(&self) -> Estado {
        self.estado.read().await.clone()
    }

    /// A emulação que vale agora pelas regras: a do jogo com regra em foco, ou a do último com regra ainda aberto.
    pub async fn modo_por_regra(&self, regras: &std::collections::BTreeMap<String, String>) -> Option<String> {
        let e = self.estado.read().await;
        if let Some(m) = regras.get(&e.foco) {
            return Some(m.clone());
        }
        e.recentes.iter().filter(|j| e.abertas.contains(&j.classe)).find_map(|j| regras.get(&j.classe).cloned())
    }

    /// O jogo de agora: a janela em foco, se não for um app comum; senão, o último com regra ainda aberto.
    pub async fn atual(&self, regras: &std::collections::BTreeMap<String, String>) -> Option<String> {
        let e = self.estado.read().await;
        if !ignorar(&e.foco) {
            return Some(e.foco.clone());
        }
        e.recentes.iter().find(|j| e.abertas.contains(&j.classe) && regras.contains_key(&j.classe)).map(|j| j.classe.clone())
    }

    /// Ouve o Hyprland (reconecta se ele reiniciar). `avisar` é chamado a cada mudança.
    pub fn iniciar(&self, avisar: tokio::sync::mpsc::UnboundedSender<()>) {
        let eu = self.clone();
        tokio::spawn(async move {
            loop {
                if let Some(sock) = socket_eventos() {
                    if let Ok(s) = tokio::net::UnixStream::connect(&sock).await {
                        eu.estado.write().await.abertas = abertas().await;
                        let mut linhas = tokio::io::BufReader::new(s).lines();
                        while let Ok(Some(l)) = linhas.next_line().await {
                            if eu.evento(&l).await {
                                let _ = avisar.send(());
                            }
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });
    }

    /// Trata uma linha de evento. Devolve se algo mudou.
    async fn evento(&self, l: &str) -> bool {
        let Some((nome, dados)) = l.split_once(">>") else { return false };
        match nome {
            "activewindow" => {
                let (classe, titulo) = dados.split_once(',').unwrap_or((dados, ""));
                let mut e = self.estado.write().await;
                e.foco = classe.to_string();
                if !ignorar(classe) {
                    e.recentes.retain(|j| j.classe != classe);
                    e.recentes.insert(0, Janela { classe: classe.into(), titulo: titulo.chars().take(60).collect() });
                    e.recentes.truncate(8);
                }
                if !e.abertas.iter().any(|c| c == classe) {
                    e.abertas.push(classe.to_string());
                }
                true
            }
            "openwindow" | "closewindow" => {
                let a = abertas().await;
                self.estado.write().await.abertas = a;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[tokio::test]
    async fn regra_vale_enquanto_o_jogo_esta_aberto() {
        let v = Vigia::default();
        let mut regras = std::collections::BTreeMap::new();
        regras.insert("steam_app_1091500".to_string(), "xbox360".to_string());
        v.evento("activewindow>>steam_app_1091500,Cyberpunk 2077").await;
        assert_eq!(v.modo_por_regra(&regras).await.as_deref(), Some("xbox360"));
        // Alt+Tab para o navegador: o jogo continua aberto, a regra continua
        v.evento("activewindow>>firefox,Mozilla Firefox").await;
        assert_eq!(v.modo_por_regra(&regras).await.as_deref(), Some("xbox360"));
        assert_eq!(v.estado().await.recentes.len(), 1, "o navegador não entra nos recentes");
        // jogo fechado
        v.estado.write().await.abertas.retain(|c| c != "steam_app_1091500");
        assert_eq!(v.modo_por_regra(&regras).await, None);
    }
}
