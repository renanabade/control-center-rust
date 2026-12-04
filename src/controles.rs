//! Controles de videogame: DualSense, DualShock 4 e Xbox.
//!
//! O kernel já entende os três (hid-playstation, hid-sony, xpad/xpadneo). Daqui o app lê o que está conectado e a
//! bateria, e acerta a cor da barra de luz dos PlayStation pela classe de LEDs do kernel (o driver não desfaz a cor
//! no meio do jogo, como aconteceria escrevendo direto no HID).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::Controles as Cfg;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tipo {
    DualSense,
    DualShock4,
    Xbox,
    Outro,
}

impl Tipo {
    pub fn nome(self) -> &'static str {
        match self {
            Tipo::DualSense => "DualSense",
            Tipo::DualShock4 => "DualShock 4",
            Tipo::Xbox => "Xbox",
            Tipo::Outro => "Controle",
        }
    }

    pub fn tem_luz(self) -> bool {
        matches!(self, Tipo::DualSense | Tipo::DualShock4)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Controle {
    pub tipo: Tipo,
    pub nome: String,
    /// "usb" ou "bluetooth"
    pub conexao: String,
    pub bateria: Option<u8>,
    pub carregando: bool,
    /// onde fica a luz (vazio: sem luz controlável, ou sem permissão)
    #[serde(skip)]
    pub luz: Vec<PathBuf>,
    pub luz_ok: bool,
    /// identificador estável enquanto estiver conectado
    pub id: String,
    /// o /dev/input/eventN principal (o que a emulação prende)
    #[serde(skip)]
    pub evento: Option<PathBuf>,
    /// emulação ativa agora ("Xbox 360"), ou vazio
    #[serde(default)]
    pub emulando: String,
}

fn ler(p: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn tipo_de(vendor: &str, product: &str) -> Tipo {
    match (vendor, product) {
        ("054c", "0ce6" | "0df2") => Tipo::DualSense,
        ("054c", "05c4" | "09cc" | "0ba0") => Tipo::DualShock4,
        ("045e", _) => Tipo::Xbox,
        _ => Tipo::Outro,
    }
}

/// O dispositivo HID "pai" de um caminho do sysfs (o diretório com nome tipo 0005:054C:0CE6.0004).
fn hid_pai(p: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(p).ok()?;
    real.ancestors()
        .find(|a| {
            let n = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
            n.len() >= 19 && n.as_bytes().get(4) == Some(&b':') && n.as_bytes().get(9) == Some(&b':')
        })
        .map(Path::to_path_buf)
}

/// Os controles conectados agora.
pub fn detectar() -> Vec<Controle> {
    let mut out: Vec<Controle> = Vec::new();
    let Ok(entradas) = std::fs::read_dir("/sys/class/input") else { return out };
    for e in entradas.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if !n.starts_with("input") {
            continue;
        }
        let base = e.path();
        // controles virtuais (os da própria emulação, os da Steam...)
        if crate::emulacao::virtual_(&base) {
            continue;
        }
        let nome = ler(base.join("name")).unwrap_or_default();
        // cada controle cria várias entradas (sensores de movimento, touchpad): só a principal interessa
        if nome.contains("Motion Sensors") || nome.contains("Touchpad") || nome.contains("Consumer Control") {
            continue;
        }
        let (Some(v), Some(p)) = (ler(base.join("id/vendor")), ler(base.join("id/product"))) else { continue };
        let tipo = tipo_de(&v, &p);
        if tipo == Tipo::Outro {
            continue;
        }
        // só a entrada que tem botões de controle (evita teclados/mouses da Microsoft, por exemplo)
        let caps = ler(base.join("capabilities/key")).unwrap_or_default();
        if tipo == Tipo::Xbox && caps.split_whitespace().count() < 4 {
            continue;
        }
        let bus = ler(base.join("id/bustype")).unwrap_or_default();
        let conexao = if bus == "0005" { "bluetooth" } else { "usb" }.to_string();
        let pai = hid_pai(&base.join("device")).unwrap_or_else(|| base.clone());
        let id = pai.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(n.clone());
        if out.iter().any(|c| c.id == id) {
            continue;
        }
        let (bateria, carregando) = bateria_de(&pai);
        let luz = if tipo.tem_luz() { luz_de(&pai) } else { vec![] };
        let luz_ok = !luz.is_empty() && luz.iter().all(|f| escrevivel(f));
        let evento = std::fs::read_dir(&base).ok().and_then(|d| {
            d.flatten()
                .map(|x| x.file_name().to_string_lossy().to_string())
                .find(|n| n.starts_with("event"))
                .map(|n| PathBuf::from("/dev/input").join(n))
        });
        out.push(Controle {
            tipo,
            nome: tipo.nome().to_string(),
            conexao,
            bateria,
            carregando,
            luz,
            luz_ok,
            id,
            evento,
            emulando: String::new(),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn escrevivel(p: &Path) -> bool {
    std::fs::OpenOptions::new().write(true).open(p).is_ok()
}

fn bateria_de(pai: &Path) -> (Option<u8>, bool) {
    let Ok(ps) = std::fs::read_dir("/sys/class/power_supply") else { return (None, false) };
    for e in ps.flatten() {
        let p = e.path();
        if ler(p.join("scope")).as_deref() != Some("Device") {
            continue;
        }
        if hid_pai(&p.join("device")).as_deref() == Some(pai) {
            let cap = ler(p.join("capacity")).and_then(|s| s.parse().ok());
            let st = ler(p.join("status")).unwrap_or_default();
            return (cap, st == "Charging" || st == "Full");
        }
    }
    (None, false)
}

/// Os arquivos da luz: DualSense tem um LED RGB (multi_intensity + brightness); o DualShock 4 tem red/green/blue.
fn luz_de(pai: &Path) -> Vec<PathBuf> {
    let Ok(leds) = std::fs::read_dir("/sys/class/leds") else { return vec![] };
    let mut rgb = None;
    let mut cores: Vec<(String, PathBuf)> = Vec::new();
    for e in leds.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        let p = e.path();
        if hid_pai(&p.join("device")).as_deref() != Some(pai) {
            continue;
        }
        if n.ends_with(":rgb:indicator") {
            rgb = Some(p);
        } else if let Some(c) = ["red", "green", "blue"].iter().find(|c| n.ends_with(&format!(":{c}"))) {
            cores.push((c.to_string(), p.join("brightness")));
        }
    }
    if let Some(p) = rgb {
        return vec![p.join("multi_intensity"), p.join("brightness")];
    }
    cores.sort_by_key(|(c, _)| ["red", "green", "blue"].iter().position(|x| x == c));
    if cores.len() == 3 { cores.into_iter().map(|(_, p)| p).collect() } else { vec![] }
}

pub fn cor_hex(s: &str) -> (u8, u8, u8) {
    let h = s.trim_start_matches('#');
    let p = |i: usize| u8::from_str_radix(h.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0);
    (p(0), p(2), p(4))
}

/// Pinta a luz de um controle. `intensidade` 0-100.
pub fn pintar(c: &Controle, cor: (u8, u8, u8), intensidade: u8) -> bool {
    let k = intensidade.min(100) as f64 / 100.0;
    let (r, g, b) = cor;
    let esc = |v: u8| ((v as f64) * k).round() as u8;
    match c.luz.len() {
        2 => {
            // DualSense: a cor em multi_intensity e o brilho geral no máximo
            std::fs::write(&c.luz[0], format!("{} {} {}", esc(r), esc(g), esc(b))).is_ok()
                && std::fs::write(&c.luz[1], "255").is_ok()
        }
        3 => [esc(r), esc(g), esc(b)].iter().zip(&c.luz).all(|(v, f)| std::fs::write(f, v.to_string()).is_ok()),
        _ => false,
    }
}

/// Uma emulação rodando: o modo e a tarefa (abortar a tarefa solta o controle).
struct Emulacao {
    modo: crate::emulacao::Modo,
    tarefa: tokio::task::JoinHandle<()>,
}

/// Mantém a lista de controles, a cor deles e a emulação em dia.
#[derive(Clone)]
pub struct Gerente {
    cfg: Arc<RwLock<Cfg>>,
    lista: Arc<RwLock<Vec<Controle>>>,
    emulacoes: Arc<tokio::sync::Mutex<std::collections::HashMap<String, Emulacao>>>,
    pub jogos: crate::jogos::Vigia,
    /// último erro da emulação (ex.: sem permissão), para o painel mostrar
    pub erro: Arc<RwLock<Option<String>>>,
    acordar: tokio::sync::mpsc::UnboundedSender<()>,
    acordar_rx: Arc<tokio::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<()>>>>,
}

impl Gerente {
    pub fn new(cfg: Cfg) -> Gerente {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Gerente {
            cfg: Arc::new(RwLock::new(cfg)),
            lista: Arc::new(RwLock::new(Vec::new())),
            emulacoes: Default::default(),
            jogos: Default::default(),
            erro: Default::default(),
            acordar: tx,
            acordar_rx: Arc::new(tokio::sync::Mutex::new(Some(rx))),
        }
    }

    pub async fn lista(&self) -> Vec<Controle> {
        let mut l = self.lista.read().await.clone();
        let em = self.emulacoes.lock().await;
        for c in &mut l {
            if let Some(e) = em.get(&c.id).filter(|e| !e.tarefa.is_finished()) {
                c.emulando = e.modo.nome().to_string();
            }
        }
        l
    }

    pub async fn aplicar_config(&self, cfg: &Cfg) {
        *self.cfg.write().await = cfg.clone();
        let cor = cor_hex(&cfg.cor);
        for c in self.lista.read().await.iter().filter(|c| c.tipo.tem_luz()) {
            pintar(c, cor, cfg.intensidade);
        }
        let _ = self.acordar.send(());
    }

    /// A emulação que vale agora: a da regra do jogo aberto (modo automático) ou a escolhida no painel.
    async fn modo_desejado(&self) -> Option<crate::emulacao::Modo> {
        let cfg = self.cfg.read().await.clone();
        let nome = match cfg.automatico {
            true => self.jogos.modo_por_regra(&cfg.por_jogo).await.unwrap_or(cfg.emulacao),
            false => cfg.emulacao,
        };
        crate::emulacao::Modo::de(&nome)
    }

    /// Começa, troca ou para a emulação de cada controle conforme o modo desejado.
    async fn acertar_emulacao(&self) {
        let modo = self.modo_desejado().await;
        let lista = self.lista.read().await.clone();
        let mut em = self.emulacoes.lock().await;
        // quem desconectou, terminou com erro ou está no modo errado: para
        em.retain(|id, e| {
            let c = lista.iter().find(|c| &c.id == id);
            let certo = c.is_some() && Some(e.modo) == modo && !e.tarefa.is_finished();
            if !certo {
                e.tarefa.abort();
            }
            certo
        });
        let Some(modo) = modo else { return };
        for c in lista.iter().filter(|c| modo.serve_para(c.tipo)) {
            if em.contains_key(&c.id) {
                continue;
            }
            let Some(ev) = c.evento.clone() else { continue };
            let (tipo, erro) = (c.tipo, self.erro.clone());
            let tarefa = tokio::spawn(async move {
                if let Err(e) = crate::emulacao::emular(ev, tipo, modo).await {
                    // controle desconectado é normal; o resto o painel mostra
                    if e.raw_os_error() != Some(19) {
                        *erro.write().await = Some(format!("Emulação: {e}"));
                    }
                }
            });
            *self.erro.write().await = None;
            em.insert(c.id.clone(), Emulacao { modo, tarefa });
        }
    }

    /// Vigia os controles: quem acabou de conectar ganha a cor escolhida e a emulação.
    pub async fn iniciar(&self) {
        let Some(mut acordar) = self.acordar_rx.lock().await.take() else { return };
        self.jogos.iniciar(self.acordar.clone());
        let eu = self.clone();
        tokio::spawn(async move {
            loop {
                let novos = tokio::task::spawn_blocking(detectar).await.unwrap_or_default();
                let antigos: Vec<String> = eu.lista.read().await.iter().map(|c| c.id.clone()).collect();
                let cfg = eu.cfg.read().await.clone();
                for c in novos.iter().filter(|c| c.tipo.tem_luz() && !antigos.contains(&c.id)) {
                    // o driver acende a luz azul ao conectar: espera ele terminar antes de pintar
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    pintar(c, cor_hex(&cfg.cor), cfg.intensidade);
                }
                *eu.lista.write().await = novos;
                eu.acertar_emulacao().await;
                // a cada 3 s, ou na hora quando muda o jogo em foco ou a configuração
                let _ = tokio::time::timeout(Duration::from_secs(3), acordar.recv()).await;
            }
        });
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn reconhece_os_controles() {
        assert_eq!(tipo_de("054c", "0ce6"), Tipo::DualSense);
        assert_eq!(tipo_de("054c", "0df2"), Tipo::DualSense);
        assert_eq!(tipo_de("054c", "09cc"), Tipo::DualShock4);
        assert_eq!(tipo_de("045e", "0b13"), Tipo::Xbox);
        assert_eq!(tipo_de("046d", "c52b"), Tipo::Outro);
    }

    #[test]
    fn le_cor_hex() {
        assert_eq!(cor_hex("#e5383b"), (0xe5, 0x38, 0x3b));
        assert_eq!(cor_hex("00ff00"), (0, 255, 0));
    }
}
