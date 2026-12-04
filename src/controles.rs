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
    /// o /dev/hidrawN (atalho, luz e LEDs do DualSense vão direto por ele)
    #[serde(skip)]
    pub hidraw: Option<PathBuf>,
    /// o /dev/input/eventN do touchpad (o clique vira Back no Xbox 360)
    #[serde(skip)]
    pub touchpad: Option<PathBuf>,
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
        let luz = if tipo == Tipo::DualShock4 { luz_de(&pai) } else { vec![] };
        let hidraw = std::fs::read_dir(pai.join("hidraw"))
            .ok()
            .and_then(|d| d.flatten().next())
            .map(|e| PathBuf::from("/dev").join(e.file_name()));
        // o DualSense recebe a luz pelo hidraw (como no Windows); o DualShock 4, pelos LEDs do kernel
        let luz_ok = match tipo {
            Tipo::DualSense => hidraw.as_deref().is_some_and(escrevivel),
            _ => !luz.is_empty() && luz.iter().all(|f| escrevivel(f)),
        };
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
            hidraw,
            touchpad: touchpad_de(&pai),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// O touchpad é uma entrada à parte do mesmo controle.
fn touchpad_de(pai: &Path) -> Option<PathBuf> {
    std::fs::read_dir("/sys/class/input").ok()?.flatten().find_map(|e| {
        let b = e.path();
        let nome = ler(b.join("name"))?;
        if !nome.ends_with("Touchpad") || hid_pai(&b.join("device")).as_deref() != Some(pai) {
            return None;
        }
        std::fs::read_dir(&b).ok()?.flatten().find_map(|x| {
            let n = x.file_name().to_string_lossy().to_string();
            n.starts_with("event").then(|| PathBuf::from("/dev/input").join(n))
        })
    })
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

/// O que o atalho do controle pede.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Atalho {
    /// "nenhuma" (DualSense puro), "xbox360" ou "ds4"
    Modo(&'static str),
    Automatico,
}

/// Lê um relatório de entrada do DualSense: (Mute segurado, direcional 0-8, 8 = solto).
pub fn ler_relatorio(r: &[u8]) -> Option<(bool, u8)> {
    // USB: relatório 0x01 de 64 bytes; Bluetooth: 0x31 com um byte a mais no começo
    let base = match (r.first(), r.len()) {
        (Some(0x01), n) if n >= 11 => 1,
        (Some(0x31), n) if n >= 12 => 2,
        _ => return None,
    };
    let dpad = r[base + 7] & 0x0f;
    let mute = r[base + 9] & 0x04 != 0;
    Some((mute, dpad))
}

/// Mute + ↑ DualSense · ← Xbox 360 · → PS4 · ↓ liga/desliga o automático (como no app do Windows).
pub fn atalho_de(dpad: u8) -> Option<Atalho> {
    match dpad {
        0 => Some(Atalho::Modo("nenhuma")),
        6 => Some(Atalho::Modo("xbox360")),
        2 => Some(Atalho::Modo("ds4")),
        4 => Some(Atalho::Automatico),
        _ => None,
    }
}

/// Lê o hidraw do DualSense até ele desconectar, mandando os atalhos apertados.
fn vigiar_atalho(hidraw: PathBuf, tx: tokio::sync::mpsc::UnboundedSender<Atalho>, saida: Arc<std::sync::Mutex<Saida>>, aviso: tokio::sync::watch::Sender<u64>) {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(&hidraw) else { return };
    let mut buf = [0u8; 128];
    let mut ultimo = 8;
    let mut mute_antes = false;
    let segurado = &crate::emulacao::ATALHO_SEGURADO;
    while let Ok(n) = f.read(&mut buf) {
        let Some((mute, dpad)) = ler_relatorio(&buf[..n]) else { continue };
        segurado.store(mute, std::sync::atomic::Ordering::Relaxed);
        if mute != mute_antes {
            // o driver acende o LED do Mute a cada aperto: reenvia na hora, com ele apagado
            mute_antes = mute;
            saida.lock().unwrap().forcar = true;
            aviso.send_modify(|x| *x += 1);
        }
        if mute && dpad != ultimo {
            if let Some(a) = atalho_de(dpad) {
                if tx.send(a).is_err() {
                    break;
                }
            }
        }
        ultimo = dpad;
    }
    segurado.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// O que o escritor do DualSense precisa saber além da config.
#[derive(Default)]
pub struct Saida {
    /// começo da última troca de modo (a barra apaga e volta respirando)
    trans: Option<std::time::Instant>,
    /// vibração curta do atalho até aqui
    vibrar_ate: Option<std::time::Instant>,
    /// manda mesmo no DualSense puro com jogo aberto (conexão, aperto do Mute, mudança na config)
    forcar: bool,
    /// modo de antes, para saber quando ele muda
    ultimo_modo: Option<String>,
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
    /// controles com o atalho sendo vigiado
    vigiados: Arc<tokio::sync::Mutex<std::collections::HashSet<String>>>,
    atalho_tx: tokio::sync::mpsc::UnboundedSender<Atalho>,
    atalho_rx: Arc<tokio::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<Atalho>>>>,
    /// estado da saída do DualSense e o aviso para os escritores mandarem agora
    saida: Arc<std::sync::Mutex<Saida>>,
    aviso: Arc<tokio::sync::watch::Sender<u64>>,
    /// config mudada pelo atalho, para o serviço gravar
    mudou_tx: tokio::sync::mpsc::UnboundedSender<Cfg>,
    mudou_rx: Arc<tokio::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<Cfg>>>>,
}

impl Gerente {
    pub fn new(cfg: Cfg) -> Gerente {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (atalho_tx, atalho_rx) = tokio::sync::mpsc::unbounded_channel();
        let (mudou_tx, mudou_rx) = tokio::sync::mpsc::unbounded_channel();
        Gerente {
            saida: Default::default(),
            aviso: Arc::new(tokio::sync::watch::channel(0).0),
            vigiados: Default::default(),
            atalho_tx,
            atalho_rx: Arc::new(tokio::sync::Mutex::new(Some(atalho_rx))),
            mudou_tx,
            mudou_rx: Arc::new(tokio::sync::Mutex::new(Some(mudou_rx))),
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
        self.pintar_ds4().await;
        self.mandar_luz(true);
        let _ = self.acordar.send(());
    }

    /// Avisa os escritores do DualSense para mandarem a saída agora.
    fn mandar_luz(&self, forcar: bool) {
        if forcar {
            self.saida.lock().unwrap().forcar = true;
        }
        self.aviso.send_modify(|x| *x += 1);
    }

    /// DualShock 4: a luz vai pelos LEDs do kernel, na cor do modo de agora.
    async fn pintar_ds4(&self) {
        let cfg = self.cfg.read().await.clone();
        let modo = self.modo_nome().await;
        let cor = cor_hex(cfg.cor_do_modo(&modo));
        for c in self.lista.read().await.iter().filter(|c| c.tipo == Tipo::DualShock4) {
            pintar(c, cor, cfg.intensidade);
        }
    }

    /// O modo que vale agora: "nenhuma", "xbox360" ou "ds4".
    pub async fn modo_nome(&self) -> String {
        self.modo_desejado().await.map(|m| match m {
            crate::emulacao::Modo::Xbox360 => "xbox360".to_string(),
            crate::emulacao::Modo::Ds4 => "ds4".to_string(),
        }).unwrap_or_else(|| "nenhuma".into())
    }

    /// Escreve a saída de um DualSense até ele desconectar: na conexão, a cada segundo (senão a Steam e o driver
    /// cobrem a cor), na hora de cada mudança e a ~30 quadros/s durante a transição.
    async fn escrever_dualsense(&self, hidraw: PathBuf, bluetooth: bool) {
        let mut f = match std::fs::OpenOptions::new().write(true).open(&hidraw) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("DualSense: não consegui abrir {} para a luz: {e}", hidraw.display());
                return;
            }
        };
        eprintln!("DualSense: luz por {} ({})", hidraw.display(), if bluetooth { "Bluetooth" } else { "USB" });
        let mut aviso = self.aviso.subscribe();
        let (mut seq, mut primeiro, mut parar_vibracao) = (0u8, true, false);
        loop {
            let espera = {
                let s = self.saida.lock().unwrap();
                let agora = std::time::Instant::now();
                if s.trans.is_some_and(|t| t.elapsed() < crate::dualsense::TRANSICAO) {
                    Duration::from_millis(33)
                } else if let Some(v) = s.vibrar_ate.filter(|v| *v > agora) {
                    v - agora + Duration::from_millis(5)
                } else {
                    Duration::from_secs(1)
                }
            };
            if !primeiro && tokio::time::timeout(espera, aviso.changed()).await.is_ok() {
                // junta várias mudanças seguidas (barra arrastada, driver escrevendo) num envio só
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            let cfg = self.cfg.read().await.clone();
            let modo = self.modo_nome().await;
            let (nivel, anim, vibrando, forcar) = {
                let mut s = self.saida.lock().unwrap();
                let t = s.trans.map(|t| t.elapsed());
                let nivel = t.map(crate::dualsense::nivel_transicao).unwrap_or(1.0);
                let anim = t.is_some_and(|t| t < crate::dualsense::TRANSICAO + Duration::from_millis(100));
                let vibrando = s.vibrar_ate.is_some_and(|v| v > std::time::Instant::now());
                (nivel, anim, vibrando, std::mem::take(&mut s.forcar))
            };
            // DualSense puro com jogo aberto: luz e LEDs são do jogo
            if modo == "nenhuma" && !anim && !forcar && !vibrando && !parar_vibracao && !primeiro {
                if self.jogos.atual(&cfg.por_jogo).await.is_some() {
                    continue;
                }
            }
            let vibrar = if vibrando { Some(true) } else if parar_vibracao { Some(false) } else { None };
            parar_vibracao = vibrando;
            let k = cfg.intensidade as f64 / 100.0 * nivel;
            let r = crate::dualsense::relatorio(bluetooth, seq, cor_hex(cfg.cor_do_modo(&modo)), k, cfg.leds_jogador, vibrar, primeiro);
            primeiro = false;
            seq = (seq + 1) & 0x0f;
            use std::io::Write;
            if let Err(e) = f.write_all(&r) {
                eprintln!("DualSense: parou de mandar a luz: {e}");
                return; // desconectou
            }
        }
    }

    /// As mudanças de config feitas pelo atalho do controle (o serviço grava).
    pub async fn mudancas(&self) -> Option<tokio::sync::mpsc::UnboundedReceiver<Cfg>> {
        self.mudou_rx.lock().await.take()
    }

    /// Atalho do controle apertado. No automático com jogo aberto, a escolha vale para aquele jogo;
    /// sem jogo, vira o modo geral e o automático desliga (como no app do Windows).
    async fn ao_atalho(&self, a: Atalho) {
        let mut cfg = self.cfg.read().await.clone();
        let texto = match a {
            Atalho::Automatico => {
                cfg.automatico = !cfg.automatico;
                if cfg.automatico { "Automático ligado".to_string() } else { "Automático desligado".to_string() }
            }
            Atalho::Modo(m) => {
                let nome = crate::emulacao::Modo::de(m).map(|x| x.nome()).unwrap_or("DualSense");
                match cfg.automatico.then_some(()).and(self.jogos.atual(&cfg.por_jogo).await) {
                    Some(jogo) => {
                        cfg.por_jogo.insert(jogo, m.to_string());
                        format!("{nome} neste jogo")
                    }
                    None => {
                        cfg.emulacao = m.to_string();
                        cfg.automatico = false;
                        nome.to_string()
                    }
                }
            }
        };
        *self.cfg.write().await = cfg.clone();
        let _ = self.mudou_tx.send(cfg.clone());
        let _ = self.acordar.send(());
        // confirmação: vibração curta; se o modo mudou, a barra apaga e volta respirando
        self.saida.lock().unwrap().vibrar_ate = Some(std::time::Instant::now() + Duration::from_millis(180));
        self.mandar_luz(true);
        let _ = tokio::process::Command::new("notify-send")
            .args(["-a", "Control Center", "-i", "input-gaming", "-t", "2500", "Controle", &texto])
            .status()
            .await;
    }

    /// Começa a vigiar o atalho dos DualSense que acabaram de aparecer.
    async fn vigiar_atalhos(&self, lista: &[Controle]) {
        let mut v = self.vigiados.lock().await;
        v.retain(|id| lista.iter().any(|c| &c.id == id));
        for c in lista.iter().filter(|c| c.tipo == Tipo::DualSense) {
            let Some(h) = c.hidraw.clone() else { continue };
            if v.insert(c.id.clone()) {
                let (tx, vig, id) = (self.atalho_tx.clone(), self.vigiados.clone(), c.id.clone());
                let (saida, aviso) = (self.saida.clone(), (*self.aviso).clone());
                let h2 = h.clone();
                tokio::spawn(async move {
                    let _ = tokio::task::spawn_blocking(move || vigiar_atalho(h2, tx, saida, aviso)).await;
                    vig.lock().await.remove(&id);
                });
                let (eu, bt) = (self.clone(), c.conexao == "bluetooth");
                tokio::spawn(async move { eu.escrever_dualsense(h, bt).await });
            }
        }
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
        let nome = self.modo_nome().await;
        let mudou = {
            let mut s = self.saida.lock().unwrap();
            let mudou = s.ultimo_modo.as_ref().is_some_and(|m| *m != nome);
            if mudou {
                s.trans = Some(std::time::Instant::now());
            }
            s.ultimo_modo = Some(nome);
            mudou
        };
        if mudou {
            self.mandar_luz(true);
            self.pintar_ds4().await;
        }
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
            let (tipo, erro, touch) = (c.tipo, self.erro.clone(), c.touchpad.clone());
            let tarefa = tokio::spawn(async move {
                if let Err(e) = crate::emulacao::emular(ev, touch, tipo, modo).await {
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
        if let Some(mut rx) = self.atalho_rx.lock().await.take() {
            let eu = self.clone();
            tokio::spawn(async move {
                while let Some(a) = rx.recv().await {
                    eu.ao_atalho(a).await;
                }
            });
        }
        let eu = self.clone();
        tokio::spawn(async move {
            loop {
                let novos = tokio::task::spawn_blocking(detectar).await.unwrap_or_default();
                let antigos: Vec<String> = eu.lista.read().await.iter().map(|c| c.id.clone()).collect();
                let cfg = eu.cfg.read().await.clone();
                for c in novos.iter().filter(|c| c.tipo == Tipo::DualShock4 && !antigos.contains(&c.id)) {
                    // o driver acende a luz azul ao conectar: espera ele terminar antes de pintar
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    pintar(c, cor_hex(cfg.cor_do_modo(&eu.modo_nome().await)), cfg.intensidade);
                }
                eu.vigiar_atalhos(&novos).await;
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
    fn le_o_atalho_nos_relatorios() {
        // USB: Mute segurado e direcional para a esquerda (6)
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[8] = 0x06;
        usb[10] = 0x04;
        assert_eq!(ler_relatorio(&usb), Some((true, 6)));
        assert_eq!(atalho_de(6), Some(Atalho::Modo("xbox360")));
        // Bluetooth: tudo um byte depois; direcional solto (8)
        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[9] = 0x08;
        assert_eq!(ler_relatorio(&bt), Some((false, 8)));
        assert_eq!(ler_relatorio(&[0x05, 1, 2]), None);
    }

    #[test]
    fn le_cor_hex() {
        assert_eq!(cor_hex("#e5383b"), (0xe5, 0x38, 0x3b));
        assert_eq!(cor_hex("00ff00"), (0, 255, 0));
    }
}
