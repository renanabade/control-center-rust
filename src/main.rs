//! control-center: central de controle para Linux/Hyprland.
//!
//! `control-center` abre o painel; `control-center daemon` é o serviço de fundo (systemd do usuário).

mod agenda;
mod config;
mod controles;
mod daemon;
mod dualsense;
mod emulacao;
mod ipc;
mod jogos;
mod lampadas;
mod rede;
mod sistema;
mod tui;
mod tuya;

use anyhow::Result;
use clap::{Parser, Subcommand};

use ipc::{Acao, Cliente, Pedido, Resposta};

#[derive(Parser)]
#[command(name = "control-center", version, about = "Central de controle: lâmpadas, cenas, monitores e controles")]
struct Args {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Abre o painel (o padrão)
    Painel,
    /// Roda o serviço de fundo
    Daemon,
    /// Liga ou desliga as lâmpadas desta rede
    Alternar,
    /// Liga as lâmpadas desta rede
    Ligar,
    /// Desliga as lâmpadas desta rede
    Desligar,
    /// Aplica uma cena pelo nome
    Cena { nome: String },
    /// Estado em JSON para a Waybar
    Barra,
}

async fn pedir(p: Pedido) -> Result<()> {
    match Cliente::conectar().await?.pedir(&p).await? {
        Resposta::Erro { mensagem } => anyhow::bail!(mensagem),
        _ => Ok(()),
    }
}

async fn barra() -> Result<()> {
    let texto = match Cliente::conectar().await {
        Err(_) => serde_json::json!({ "text": "󰕮", "class": "parado", "tooltip": "Control Center: o serviço está parado" }),
        Ok(mut c) => match c.pedir(&Pedido::Painel).await? {
            Resposta::Painel(p) => {
                let aqui: Vec<_> = p.lampadas.iter().filter(|l| l.nesta_rede).collect();
                let acesas = aqui.iter().filter(|l| l.ligada && l.online).count();
                let mut dica = String::new();
                for l in &aqui {
                    let st = if !l.online {
                        "sem conexão".to_string()
                    } else if l.ligada {
                        format!("{}%", l.brilho)
                    } else {
                        "apagada".into()
                    };
                    dica.push_str(&format!("{}: {st}\n", l.nome));
                }
                for c in &p.controles {
                    let bat = c.bateria.map(|b| format!(" {b}%")).unwrap_or_default();
                    dica.push_str(&format!("{}{bat}\n", c.nome));
                }
                dica.push_str("Clique: painel   Direito: liga/desliga");
                // sem lâmpada nesta rede: o ícone do painel; com lâmpadas: acesa ou apagada
                let (texto, classe) = if aqui.is_empty() {
                    ("󰕮", "vazio")
                } else if acesas > 0 {
                    ("󰛨", "on")
                } else {
                    ("󰛩", "off")
                };
                if aqui.is_empty() {
                    dica = dica.replace("Clique: painel   Direito: liga/desliga", "Control Center\nClique: abre o painel");
                }
                serde_json::json!({ "text": texto, "class": classe, "tooltip": dica })
            }
            _ => serde_json::json!({ "text": "" }),
        },
    };
    println!("{texto}");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let todas = Vec::new;
    match Args::parse().cmd.unwrap_or(Cmd::Painel) {
        Cmd::Painel => tui::rodar().await,
        Cmd::Daemon => daemon::rodar().await,
        Cmd::Alternar => pedir(Pedido::Lampadas { ids: todas(), acao: Acao::Alternar }).await,
        Cmd::Ligar => pedir(Pedido::Lampadas { ids: todas(), acao: Acao::Ligar { brilho: None, temperatura: None } }).await,
        Cmd::Desligar => pedir(Pedido::Lampadas { ids: todas(), acao: Acao::Desligar }).await,
        Cmd::Cena { nome } => pedir(Pedido::Cena { nome }).await,
        Cmd::Barra => barra().await,
    }
}
