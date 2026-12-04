//! Conversa entre o painel (e a barra) e o serviço de fundo: JSON, uma linha por mensagem, num socket Unix em
//! `$XDG_RUNTIME_DIR` (só o próprio usuário acessa).

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::config::Config;
use crate::lampadas::Estado;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "acao", rename_all = "snake_case")]
pub enum Acao {
    Alternar,
    Ligar { brilho: Option<u8>, temperatura: Option<u8> },
    Desligar,
    Brilho { valor: u8 },
    Temperatura { valor: u8 },
    Cor { matiz: u16, saturacao: u16 },
    Timer { minutos: u32 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "pedido", rename_all = "snake_case")]
pub enum Pedido {
    /// tudo o que o painel mostra
    Painel,
    /// `ids` vazio: todas as lâmpadas desta rede
    Lampadas { ids: Vec<String>, acao: Acao },
    Cena { nome: String },
    /// grava a configuração editada no painel
    SalvarConfig { config: Box<Config> },
    /// começa o login no Smart Life: devolve o texto do QR
    EntrarConta { user_code: String },
    CancelarLogin,
    /// procura agora as lâmpadas que ainda não têm IP
    Procurar,
    /// testa o Bluetooth de uma lâmpada (liga por ele)
    TestarBluetooth { id: String },
    /// tela do notebook, monitores externos e luz noturna
    Telas,
    /// `barramento` vazio: a tela do notebook
    Brilho { barramento: Option<u32>, valor: u8 },
    LuzNoturna { ligar: bool },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Login {
    /// texto a codificar no QR (vazio: ainda gerando)
    pub qr: String,
    pub mensagem: String,
    pub terminado: bool,
    pub erro: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Painel {
    pub lampadas: Vec<Estado>,
    pub config: Config,
    pub redes: Vec<String>,
    pub login: Option<Login>,
    /// avisos para o usuário (ex.: "porta 6666 bloqueada pelo firewall")
    pub avisos: Vec<String>,
    pub controles: Vec<crate::controles::Controle>,
    /// janelas usadas há pouco (para criar regras do modo automático)
    #[serde(default)]
    pub jogos: Vec<crate::jogos::Janela>,
    /// modo dos controles que vale agora ("nenhuma", "xbox360", "ds4")
    #[serde(default)]
    pub modo_controle: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "r", rename_all = "snake_case")]
pub enum Resposta {
    Ok,
    Painel(Box<Painel>),
    Login { qr: String },
    Telas { tela: Option<u8>, monitores: Vec<crate::sistema::Monitor>, luz_noturna: bool },
    Erro { mensagem: String },
}

/// Uma conexão com o serviço.
pub struct Cliente {
    leitor: BufReader<tokio::net::unix::OwnedReadHalf>,
    escritor: tokio::net::unix::OwnedWriteHalf,
}

impl Cliente {
    pub async fn conectar() -> Result<Cliente> {
        let s = UnixStream::connect(crate::config::socket())
            .await
            .map_err(|_| anyhow!("o serviço do control-center não está rodando (systemctl --user start control-center)"))?;
        let (r, w) = s.into_split();
        Ok(Cliente { leitor: BufReader::new(r), escritor: w })
    }

    pub async fn pedir(&mut self, p: &Pedido) -> Result<Resposta> {
        let mut linha = serde_json::to_string(p)?;
        linha.push('\n');
        self.escritor.write_all(linha.as_bytes()).await?;
        let mut resp = String::new();
        if self.leitor.read_line(&mut resp).await? == 0 {
            return Err(anyhow!("o serviço fechou a conexão"));
        }
        Ok(serde_json::from_str(&resp)?)
    }
}
