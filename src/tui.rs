//! O painel: um app de terminal (ratatui) que abre numa janela flutuante, com as cores do tema do sistema.
//!
//! Teclado: Tab/Shift+Tab troca de aba, ↑↓ escolhe, ←→ ajusta, Enter/Espaço ativa, Esc/q fecha.
//! Mouse: clique em abas, botões e barras; a rodinha ajusta a barra embaixo do ponteiro.

use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
    MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};
use tokio::sync::mpsc;

use crate::config::{Cena, ItemAgenda};
use crate::ipc::{Acao, Cliente, Painel, Pedido, Resposta};
use crate::sistema::Monitor;

// ---------------------------------------------------------------- cores do tema

#[derive(Clone, Copy)]
struct Tema {
    sup: Color,
    borda: Color,
    texto: Color,
    fraco: Color,
    destaque: Color,
    verde: Color,
    amarelo: Color,
}

fn hex(s: &str) -> Option<Color> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let p = |i| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some(Color::Rgb(p(0)?, p(2)?, p(4)?))
}

/// Lê a paleta do tema do sistema (theme-set). Sem ela, usa as cores do terminal.
fn tema() -> Tema {
    let padrao = Tema {
        sup: Color::Black,
        borda: Color::DarkGray,
        texto: Color::White,
        fraco: Color::Gray,
        destaque: Color::Red,
        verde: Color::Green,
        amarelo: Color::Yellow,
    };
    let nome = dirs::state_dir()
        .map(|d| d.join("theme/current"))
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|s| s.trim().to_string());
    let Some(nome) = nome else { return padrao };
    let Some(pal) = dirs::config_dir().map(|d| d.join("theme/themes").join(&nome).join("palette")) else {
        return padrao;
    };
    let Ok(txt) = std::fs::read_to_string(pal) else { return padrao };
    let get = |k: &str| txt.lines().find_map(|l| l.strip_prefix(&format!("{k}=")).and_then(|v| hex(v.trim_matches('"'))));
    Tema {
        sup: get("surface").unwrap_or(padrao.sup),
        borda: get("overlay").unwrap_or(padrao.borda),
        texto: get("fg").unwrap_or(padrao.texto),
        fraco: get("fg_dim").unwrap_or(padrao.fraco),
        destaque: get("accent").unwrap_or(padrao.destaque),
        verde: get("green").unwrap_or(padrao.verde),
        amarelo: get("yellow").unwrap_or(padrao.amarelo),
    }
}

// ---------------------------------------------------------------- estado do painel

const ABAS: [&str; 5] = ["Lâmpadas", "Cenas", "Telas", "Controles", "Configurações"];
const TIMERS: [u32; 5] = [15, 30, 60, 120, 0];
const CORES: [(&str, &str); 8] = [
    ("Vermelho", "#e5383b"),
    ("Laranja", "#ff7a00"),
    ("Amarelo", "#ffd000"),
    ("Verde", "#2bd96b"),
    ("Ciano", "#00c8ff"),
    ("Azul", "#2f5bff"),
    ("Roxo", "#9b4dff"),
    ("Branco", "#ffffff"),
];
const EMULACOES: [(&str, &str); 3] = [("nenhuma", "Nenhuma"), ("xbox360", "Xbox 360"), ("ds4", "DualShock 4")];
const DIAS: [&str; 7] = ["dom", "seg", "ter", "qua", "qui", "sex", "sáb"];
/// marcador das áreas clicáveis das abas (ficam no fim do espaço de índices)
const ABA_BASE: usize = usize::MAX - 16;

/// O que está aberto por cima do painel.
enum Modal {
    /// pergunta um texto; `destino` diz o que fazer com ele
    Texto { titulo: String, dica: String, valor: String, destino: Destino },
    /// login no Smart Life
    Login,
    Cena { indice: Option<usize>, c: Cena, campo: usize },
    Agenda { indice: Option<usize>, item: ItemAgenda, campo: usize },
    Confirmar { pergunta: String, acao: Confirma },
    Ajuda,
}

#[derive(Clone)]
enum Destino {
    UserCode,
    Renomear(String),
    BleMac(String),
    CorHex,
}

#[derive(Clone)]
enum Confirma {
    RemoverLampada(String),
    RemoverCena(usize),
    RemoverAgenda(usize),
}

/// Uma área clicável: onde fica e a que linha pertence.
#[derive(Clone)]
struct Alvo {
    area: Rect,
    foco: usize,
    /// para linhas com vários botões: qual deles
    sub: Option<usize>,
    /// barra: o clique escolhe o valor pela posição
    barra: bool,
}

/// Uma linha desenhada: texto, índice da linha focável, posições dos botões e se é uma barra.
type Desenho = (Vec<Line<'static>>, Option<usize>, Vec<(u16, u16)>, bool);

struct App {
    cli: Cliente,
    p: Painel,
    tema: Tema,
    aba: usize,
    foco: usize,
    /// coluna escolhida numa linha de botões
    sub: usize,
    /// lâmpada escolhida nos "chips": 0 = todas, n = a n-ésima desta rede
    chip: usize,
    modal: Option<Modal>,
    aviso: Option<(String, Instant, bool)>,
    alvos: Vec<Alvo>,
    telas: Option<(Option<u8>, Vec<Monitor>, bool)>,
    telas_lidas: Option<Instant>,
    /// resposta das telas chega por aqui (o ddcutil demora alguns segundos)
    telas_tx: mpsc::UnboundedSender<(Option<u8>, Vec<Monitor>, bool)>,
    sair: bool,
}

/// O que cada linha da aba é.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Linha {
    Chips,
    Energia,
    Brilho,
    Modo,
    Temperatura,
    Matiz,
    Saturacao,
    Predefinicoes,
    Timer,
    CenaItem(usize),
    NovaCena,
    AgendaLigada,
    AgendaItem(usize),
    NovoHorario,
    LuzNoturna,
    TelaNotebook,
    Monitor(usize),
    Cor,
    CorPorModo,
    Intensidade,
    LedsJogador,
    Emulacao,
    Automatico,
    /// regra do modo automático (índice em `por_jogo`)
    Regra(usize),
    /// janela usada há pouco, sem regra ainda
    Recente(usize),
    PermissaoLuz,
    Conta,
    LampadaCfg(usize),
    Procurar,
    Firewall,
    IniciarComSistema,
}

fn fmt_min(m: u32) -> String {
    if m < 60 { format!("{m} min") } else { format!("{} h", m / 60) }
}

fn fmt_restante(s: u32) -> String {
    let m = s.div_ceil(60);
    if m < 60 { format!("{m} min") } else { format!("{} h {:02}", m / 60, m % 60) }
}

fn dias_txt(d: &[u8]) -> String {
    if d.is_empty() { "todos os dias".into() } else { d.iter().map(|x| DIAS[*x as usize % 7]).collect::<Vec<_>>().join(" ") }
}

// ---------------------------------------------------------------- ações com senha (pkexec)

/// só da rede local: os avisos das lâmpadas nunca vêm da internet
const REGRA_FIREWALL: &str = "for r in 192.168.0.0/16 10.0.0.0/8 172.16.0.0/12; do \
ufw allow proto udp from $r to any port 6666:6667 comment 'lampadas Tuya' || exit 1; done";
const REGRA_LUZ: &str = r#"cat > /etc/udev/rules.d/71-control-center-leds.rules <<'EOF'
# control-center: deixa quem está logado mudar a cor da luz dos controles PlayStation
ACTION=="add", SUBSYSTEM=="leds", KERNEL=="*:rgb:indicator", RUN+="/bin/chmod a+w /sys%p/multi_intensity /sys%p/brightness"
ACTION=="add", SUBSYSTEM=="leds", KERNEL=="*:red|*:green|*:blue|*:global", RUN+="/bin/chmod a+w /sys%p/brightness"
EOF
udevadm control --reload && udevadm trigger --subsystem-match=leds --action=add"#;

/// Roda um comando como root pedindo a senha na janela do polkit.
async fn privilegiado(script: &str) -> bool {
    tokio::process::Command::new("pkexec")
        .args(["sh", "-c", script])
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------- lógica

impl App {
    fn aqui(&self) -> Vec<&crate::lampadas::Estado> {
        self.p.lampadas.iter().filter(|l| l.nesta_rede).collect()
    }

    /// ids das lâmpadas escolhidas (vazio = todas desta rede).
    fn alvo_ids(&self) -> Vec<String> {
        let aqui = self.aqui();
        if self.chip == 0 || self.chip > aqui.len() { vec![] } else { vec![aqui[self.chip - 1].id.clone()] }
    }

    /// O estado que o painel mostra: o da lâmpada escolhida, ou de uma acesa do grupo.
    fn ref_lampada(&self) -> Option<crate::lampadas::Estado> {
        let aqui = self.aqui();
        if aqui.is_empty() {
            return None;
        }
        if self.chip > 0 && self.chip <= aqui.len() {
            return Some(aqui[self.chip - 1].clone());
        }
        let r = aqui.iter().find(|l| l.ligada && l.online).or_else(|| aqui.iter().find(|l| l.online)).unwrap_or(&aqui[0]);
        let mut e = (*r).clone();
        e.ligada = aqui.iter().any(|l| l.ligada && l.online);
        e.online = aqui.iter().any(|l| l.online);
        e.ocupada = aqui.iter().any(|l| l.ocupada);
        Some(e)
    }

    fn linhas(&self) -> Vec<Linha> {
        use Linha::*;
        match self.aba {
            0 => {
                if self.aqui().is_empty() {
                    return vec![];
                }
                let cor = self.ref_lampada().map(|e| e.modo == "colour").unwrap_or(false);
                let mut v = vec![Chips, Energia, Brilho, Modo];
                if cor {
                    v.extend([Matiz, Saturacao]);
                } else {
                    v.push(Temperatura);
                }
                v.extend([Predefinicoes, Timer]);
                v
            }
            1 => {
                let mut v: Vec<Linha> = (0..self.p.config.cenas.len()).map(CenaItem).collect();
                v.extend([NovaCena, AgendaLigada]);
                v.extend((0..self.p.config.agenda.itens.len()).map(AgendaItem));
                v.push(NovoHorario);
                v
            }
            2 => {
                let mut v = vec![LuzNoturna, TelaNotebook];
                if let Some((_, ms, _)) = &self.telas {
                    v.extend((0..ms.len()).map(Monitor));
                }
                v
            }
            3 => {
                let mut v = vec![Cor, CorPorModo, Intensidade, LedsJogador, Emulacao, Automatico];
                if self.p.config.controles.automatico {
                    v.extend((0..self.p.config.controles.por_jogo.len()).map(Regra));
                    v.extend((0..self.recentes_sem_regra().len()).map(Recente));
                }
                if self.p.controles.iter().any(|c| c.tipo.tem_luz() && !c.luz_ok) {
                    v.push(PermissaoLuz);
                }
                v
            }
            _ => {
                let mut v = vec![Conta];
                v.extend((0..self.p.config.lampadas.len()).map(LampadaCfg));
                v.extend([Procurar, Firewall, IniciarComSistema]);
                v
            }
        }
    }

    fn recentes_sem_regra(&self) -> Vec<crate::jogos::Janela> {
        self.p.jogos.iter().filter(|j| !self.p.config.controles.por_jogo.contains_key(&j.classe)).cloned().collect()
    }

    /// (classe, emulação) da n-ésima regra.
    fn regra(&self, i: usize) -> Option<(String, String)> {
        self.p.config.controles.por_jogo.iter().nth(i).map(|(a, b)| (a.clone(), b.clone()))
    }

    /// Título conhecido de uma classe (o da janela vista por último).
    fn titulo_de(&self, classe: &str) -> String {
        let t = self.p.jogos.iter().find(|j| j.classe == classe).map(|j| j.titulo.clone()).unwrap_or_default();
        if t.is_empty() { classe.to_string() } else { t }
    }

    fn avisar(&mut self, msg: impl Into<String>, erro: bool) {
        self.aviso = Some((msg.into(), Instant::now(), erro));
    }

    async fn pedir(&mut self, p: Pedido) -> Option<Resposta> {
        match self.cli.pedir(&p).await {
            Ok(Resposta::Erro { mensagem }) => {
                self.avisar(mensagem, true);
                None
            }
            Ok(r) => Some(r),
            Err(e) => {
                self.avisar(format!("serviço: {e}"), true);
                if let Ok(c) = Cliente::conectar().await {
                    self.cli = c;
                }
                None
            }
        }
    }

    async fn atualizar(&mut self) {
        if let Some(Resposta::Painel(p)) = self.pedir(Pedido::Painel).await {
            self.p = *p;
        }
        if self.chip > self.aqui().len() {
            self.chip = 0;
        }
        self.foco = self.foco.min(self.linhas().len().saturating_sub(1));
        if self.aba == 2 && self.telas_lidas.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
            self.ler_telas().await;
        }
    }

    /// Pede as telas numa conexão à parte, sem travar o painel.
    async fn ler_telas(&mut self) {
        self.telas_lidas = Some(Instant::now());
        let tx = self.telas_tx.clone();
        tokio::spawn(async move {
            let Ok(mut c) = Cliente::conectar().await else { return };
            if let Ok(Resposta::Telas { tela, monitores, luz_noturna }) = c.pedir(&Pedido::Telas).await {
                let _ = tx.send((tela, monitores, luz_noturna));
            }
        });
    }

    async fn lampada(&mut self, acao: Acao) {
        let ids = self.alvo_ids();
        self.pedir(Pedido::Lampadas { ids, acao }).await;
    }

    async fn salvar(&mut self) {
        let c = Box::new(self.p.config.clone());
        if self.pedir(Pedido::SalvarConfig { config: c }).await.is_some() {
            self.avisar("Salvo", false);
        }
    }

    /// Mostra o ajuste na hora, sem esperar a próxima leitura.
    fn ajuste_local(&mut self, f: impl Fn(&mut crate::lampadas::Estado)) {
        let ids = self.alvo_ids();
        for l in self.p.lampadas.iter_mut().filter(|l| l.nesta_rede && (ids.is_empty() || ids.contains(&l.id))) {
            f(l);
        }
    }

    /// ←/→ numa linha (`delta` = -1/+1; com Shift, passos maiores).
    async fn ajustar(&mut self, l: Linha, delta: i32, grande: bool) {
        let passo = if grande { 10 } else { 5 };
        let e = self.ref_lampada();
        match l {
            Linha::Chips => {
                let n = self.aqui().len() as i32 + 1;
                self.chip = (self.chip as i32 + delta).rem_euclid(n) as usize;
            }
            Linha::Brilho => {
                if let Some(e) = e {
                    let v = (e.brilho as i32 + delta * passo).clamp(1, 100) as u8;
                    self.ajuste_local(|x| x.brilho = v);
                    self.lampada(Acao::Brilho { valor: v }).await;
                }
            }
            Linha::Temperatura => {
                if let Some(e) = e {
                    let v = (e.temperatura as i32 + delta * passo).clamp(0, 100) as u8;
                    self.ajuste_local(|x| x.temperatura = v);
                    self.lampada(Acao::Temperatura { valor: v }).await;
                }
            }
            Linha::Matiz => {
                if let Some(e) = e {
                    let v = (e.matiz as i32 + delta * if grande { 30 } else { 10 }).rem_euclid(360) as u16;
                    self.ajuste_local(|x| x.matiz = v);
                    self.lampada(Acao::Cor { matiz: v, saturacao: e.saturacao }).await;
                }
            }
            Linha::Saturacao => {
                if let Some(e) = e {
                    let v = (e.saturacao as i32 + delta * passo * 10).clamp(0, 1000) as u16;
                    self.ajuste_local(|x| x.saturacao = v);
                    self.lampada(Acao::Cor { matiz: e.matiz, saturacao: v }).await;
                }
            }
            Linha::Modo => {
                if let Some(e) = e {
                    if e.modo == "colour" {
                        self.ajuste_local(|x| x.modo = "white".into());
                        self.lampada(Acao::Temperatura { valor: e.temperatura }).await;
                    } else {
                        let s = e.saturacao.max(500);
                        self.ajuste_local(|x| {
                            x.modo = "colour".into();
                            x.saturacao = s;
                        });
                        self.lampada(Acao::Cor { matiz: e.matiz, saturacao: s }).await;
                    }
                }
            }
            Linha::Predefinicoes => {
                let n = self.p.config.predefinicoes.len().max(1) as i32;
                self.sub = (self.sub as i32 + delta).rem_euclid(n) as usize;
            }
            Linha::Timer => self.sub = (self.sub as i32 + delta).rem_euclid(TIMERS.len() as i32) as usize,
            Linha::TelaNotebook | Linha::Monitor(_) => {
                let atual = match (&self.telas, l) {
                    (Some((_, ms, _)), Linha::Monitor(i)) => ms[i].brilho.unwrap_or(50),
                    (Some((tela, _, _)), _) => tela.unwrap_or(50),
                    _ => return,
                };
                let v = (atual as i32 + delta * passo).clamp(1, 100) as f64 / 100.0;
                self.definir_barra(l, v).await;
            }
            Linha::Cor => self.sub = (self.sub as i32 + delta).rem_euclid(CORES.len() as i32 + 1) as usize,
            Linha::Intensidade => {
                let v = (self.p.config.controles.intensidade as i32 + delta * passo).clamp(0, 100) as u8;
                self.p.config.controles.intensidade = v;
                self.salvar().await;
            }
            Linha::Emulacao => {
                let i = EMULACOES.iter().position(|(k, _)| *k == self.p.config.controles.emulacao).unwrap_or(0) as i32;
                self.p.config.controles.emulacao = EMULACOES[(i + delta).rem_euclid(3) as usize].0.into();
                self.salvar().await;
            }
            Linha::Regra(i) => {
                if let Some((classe, modo)) = self.regra(i) {
                    let k = EMULACOES.iter().position(|(m, _)| *m == modo).unwrap_or(0) as i32;
                    let novo = EMULACOES[(k + delta).rem_euclid(3) as usize].0.to_string();
                    self.p.config.controles.por_jogo.insert(classe, novo);
                    self.salvar().await;
                }
            }
            _ => {}
        }
    }

    /// Valor escolhido numa barra (0.0 a 1.0), pelo mouse ou pelas setas.
    async fn definir_barra(&mut self, l: Linha, pct: f64) {
        let v100 = (pct * 100.0).round().clamp(0.0, 100.0) as u8;
        match l {
            Linha::Brilho => {
                let v = v100.max(1);
                self.ajuste_local(|x| x.brilho = v);
                self.lampada(Acao::Brilho { valor: v }).await;
            }
            Linha::Temperatura => {
                self.ajuste_local(|x| x.temperatura = v100);
                self.lampada(Acao::Temperatura { valor: v100 }).await;
            }
            Linha::Matiz => {
                let s = self.ref_lampada().map(|e| e.saturacao).unwrap_or(1000);
                let h = (pct * 359.0).round() as u16;
                self.ajuste_local(|x| x.matiz = h);
                self.lampada(Acao::Cor { matiz: h, saturacao: s }).await;
            }
            Linha::Saturacao => {
                let h = self.ref_lampada().map(|e| e.matiz).unwrap_or(0);
                let s = (pct * 1000.0).round() as u16;
                self.ajuste_local(|x| x.saturacao = s);
                self.lampada(Acao::Cor { matiz: h, saturacao: s }).await;
            }
            Linha::Intensidade => {
                self.p.config.controles.intensidade = v100;
                self.salvar().await;
            }
            Linha::TelaNotebook | Linha::Monitor(_) => {
                let v = v100.max(1);
                let Some((tela, ms, _)) = &mut self.telas else { return };
                let barramento = match l {
                    Linha::Monitor(i) => {
                        ms[i].brilho = Some(v);
                        Some(ms[i].barramento)
                    }
                    _ => {
                        *tela = Some(v);
                        None
                    }
                };
                self.pedir(Pedido::Brilho { barramento, valor: v }).await;
            }
            _ => {}
        }
    }

    /// Enter/Espaço/clique numa linha.
    async fn ativar(&mut self, l: Linha) {
        match l {
            Linha::Energia => {
                self.ajuste_local(|x| x.ocupada = true);
                self.lampada(Acao::Alternar).await;
            }
            Linha::Modo | Linha::Emulacao => self.ajustar(l, 1, false).await,
            Linha::Predefinicoes => {
                if let Some(p) = self.p.config.predefinicoes.get(self.sub).cloned() {
                    self.lampada(Acao::Ligar { brilho: Some(p.brilho), temperatura: Some(p.temperatura) }).await;
                    self.avisar(format!("{} ({}%)", p.nome, p.brilho), false);
                }
            }
            Linha::Timer => {
                let m = TIMERS[self.sub.min(TIMERS.len() - 1)];
                self.lampada(Acao::Timer { minutos: m }).await;
                self.avisar(if m == 0 { "Timer cancelado".into() } else { format!("Desliga em {}", fmt_min(m)) }, false);
            }
            Linha::CenaItem(i) => {
                let nome = self.p.config.cenas[i].nome.clone();
                if self.pedir(Pedido::Cena { nome: nome.clone() }).await.is_some() {
                    self.avisar(format!("Cena \"{nome}\" aplicada"), false);
                }
            }
            Linha::NovaCena => {
                self.modal = Some(Modal::Cena {
                    indice: None,
                    c: Cena { nome: String::new(), lampada: Some((50, 50)), ..Default::default() },
                    campo: 0,
                })
            }
            Linha::AgendaLigada => {
                self.p.config.agenda.ligada = !self.p.config.agenda.ligada;
                self.salvar().await;
            }
            Linha::AgendaItem(i) => {
                let item = self.p.config.agenda.itens[i].clone();
                self.modal = Some(Modal::Agenda { indice: Some(i), item, campo: 0 });
            }
            Linha::NovoHorario => {
                let cena = self.p.config.cenas.first().map(|c| c.nome.clone()).unwrap_or_default();
                self.modal = Some(Modal::Agenda { indice: None, item: ItemAgenda { hora: "22:00".into(), cena, dias: vec![] }, campo: 0 });
            }
            Linha::LuzNoturna => {
                let ligada = self.telas.as_ref().map(|t| t.2).unwrap_or(false);
                self.pedir(Pedido::LuzNoturna { ligar: !ligada }).await;
                if let Some(t) = self.telas.as_mut() {
                    t.2 = !ligada;
                }
            }
            Linha::Cor => {
                let modo = self.p.modo_controle.clone();
                if self.sub == CORES.len() {
                    self.modal = Some(Modal::Texto {
                        titulo: "Cor da luz dos controles".into(),
                        dica: "Em hexa, como #e5383b".into(),
                        valor: self.p.config.controles.cor_do_modo(&modo).to_string(),
                        destino: Destino::CorHex,
                    });
                } else {
                    *self.p.config.controles.cor_do_modo_mut(&modo) = CORES[self.sub].1.into();
                    self.salvar().await;
                }
            }
            Linha::CorPorModo => {
                self.p.config.controles.cor_por_modo = !self.p.config.controles.cor_por_modo;
                self.salvar().await;
            }
            Linha::LedsJogador => {
                self.p.config.controles.leds_jogador = !self.p.config.controles.leds_jogador;
                self.salvar().await;
            }
            Linha::Automatico => {
                self.p.config.controles.automatico = !self.p.config.controles.automatico;
                self.salvar().await;
            }
            Linha::Recente(i) => {
                if let Some(j) = self.recentes_sem_regra().get(i).cloned() {
                    self.p.config.controles.por_jogo.insert(j.classe.clone(), "xbox360".into());
                    self.salvar().await;
                    self.avisar(format!("{}: Xbox 360 (←→ muda)", self.titulo_de(&j.classe)), false);
                    // o foco vai para a regra nova
                    let pos = self.p.config.controles.por_jogo.keys().position(|c| *c == j.classe);
                    if let Some(k) = pos.and_then(|r| self.idx(Linha::Regra(r))) {
                        self.foco = k;
                    }
                }
            }
            Linha::PermissaoLuz => {
                let ok = privilegiado(REGRA_LUZ).await;
                self.avisar(if ok { "Pronto: desconecte e conecte o controle de novo" } else { "Cancelado" }, !ok);
            }
            Linha::Conta => {
                self.modal = Some(Modal::Texto {
                    titulo: "Entrar com a conta Smart Life".into(),
                    dica: "Digite o User Code. No app Smart Life: Eu → engrenagem → Conta e Segurança → User Code".into(),
                    valor: self.p.config.user_code.clone(),
                    destino: Destino::UserCode,
                })
            }
            Linha::LampadaCfg(i) => {
                let l = self.p.config.lampadas[i].clone();
                self.modal = Some(Modal::Texto {
                    titulo: "Nome da lâmpada".into(),
                    dica: "Enter salva".into(),
                    valor: l.nome,
                    destino: Destino::Renomear(l.id),
                })
            }
            Linha::Procurar => {
                self.pedir(Pedido::Procurar).await;
                self.avisar("Procurando lâmpadas na rede…", false);
            }
            Linha::Firewall => {
                let ok = privilegiado(REGRA_FIREWALL).await;
                self.avisar(if ok { "Firewall liberado para as lâmpadas da rede local" } else { "Cancelado" }, !ok);
            }
            Linha::IniciarComSistema => {
                let ok = tokio::process::Command::new("systemctl")
                    .args(["--user", "enable", "control-center.service"])
                    .status()
                    .await
                    .map(|s| s.success())
                    .unwrap_or(false);
                self.avisar(if ok { "O serviço sobe junto com o sistema" } else { "Não consegui ativar o serviço" }, !ok);
            }
            _ => self.ajustar(l, 1, false).await,
        }
    }

    /// Teclas de atalho de uma linha (além de Enter e setas). Devolve se tratou.
    async fn tecla_linha(&mut self, l: Linha, c: char) -> bool {
        match (l, c) {
            (Linha::CenaItem(i), 'e') => {
                let c = self.p.config.cenas[i].clone();
                self.modal = Some(Modal::Cena { indice: Some(i), c, campo: 0 });
            }
            (Linha::CenaItem(i), 'd') => {
                let pergunta = format!("Remover a cena \"{}\"?", self.p.config.cenas[i].nome);
                self.modal = Some(Modal::Confirmar { pergunta, acao: Confirma::RemoverCena(i) });
            }
            (Linha::Regra(i), 'd') => {
                if let Some((classe, _)) = self.regra(i) {
                    self.p.config.controles.por_jogo.remove(&classe);
                    self.salvar().await;
                    self.foco = self.foco.min(self.linhas().len().saturating_sub(1));
                }
            }
            (Linha::AgendaItem(i), 'e') => self.ativar(Linha::AgendaItem(i)).await,
            (Linha::AgendaItem(i), 'd') => {
                let pergunta = format!("Remover o horário {}?", self.p.config.agenda.itens[i].hora);
                self.modal = Some(Modal::Confirmar { pergunta, acao: Confirma::RemoverAgenda(i) });
            }
            (Linha::LampadaCfg(i), 'b') => {
                let l = self.p.config.lampadas[i].clone();
                self.modal = Some(Modal::Texto {
                    titulo: format!("Bluetooth de {}", l.nome),
                    dica: "MAC no formato AA:BB:CC:11:22:33 (vazio = sem). Serve para acordar a lâmpada quando o Wi-Fi dela dorme.".into(),
                    valor: l.ble_mac,
                    destino: Destino::BleMac(l.id),
                });
            }
            (Linha::LampadaCfg(i), 't') => {
                let id = self.p.config.lampadas[i].id.clone();
                self.avisar("Ligando pelo Bluetooth…", false);
                if self.pedir(Pedido::TestarBluetooth { id }).await.is_some() {
                    self.avisar("Bluetooth funcionou", false);
                }
            }
            (Linha::LampadaCfg(i), 'd') => {
                let l = &self.p.config.lampadas[i];
                self.modal = Some(Modal::Confirmar {
                    pergunta: format!("Remover \"{}\" do app?", l.nome),
                    acao: Confirma::RemoverLampada(l.id.clone()),
                });
            }
            (Linha::LampadaCfg(i), 'e') => self.ativar(Linha::LampadaCfg(i)).await,
            _ => return false,
        }
        true
    }

    async fn confirmar(&mut self, a: Confirma) {
        match a {
            Confirma::RemoverLampada(id) => self.p.config.lampadas.retain(|l| l.id != id),
            Confirma::RemoverCena(i) => {
                self.p.config.cenas.remove(i);
            }
            Confirma::RemoverAgenda(i) => {
                self.p.config.agenda.itens.remove(i);
            }
        }
        self.salvar().await;
        self.foco = self.foco.min(self.linhas().len().saturating_sub(1));
    }

    /// O texto de um diálogo foi confirmado. Devolve se o diálogo deve fechar.
    async fn texto_pronto(&mut self, destino: &Destino, valor: &str) -> bool {
        let v = valor.trim().to_string();
        match destino {
            Destino::UserCode => {
                if let Some(Resposta::Login { .. }) = self.pedir(Pedido::EntrarConta { user_code: v }).await {
                    self.atualizar().await;
                    self.modal = Some(Modal::Login);
                }
                return false;
            }
            Destino::Renomear(id) => {
                if let Some(l) = self.p.config.lampadas.iter_mut().find(|l| &l.id == id) {
                    l.nome = v;
                }
            }
            Destino::BleMac(id) => {
                if !v.is_empty() && crate::tuya::ble::ler_mac(&v).is_none() {
                    self.avisar("MAC inválido: use o formato AA:BB:CC:11:22:33", true);
                    return false;
                }
                if let Some(l) = self.p.config.lampadas.iter_mut().find(|l| &l.id == id) {
                    l.ble_mac = v.to_uppercase();
                }
            }
            Destino::CorHex => {
                let h = format!("#{}", v.trim_start_matches('#').to_lowercase());
                if hex(&h).is_none() {
                    self.avisar("Cor inválida: use #rrggbb", true);
                    return false;
                }
                let modo = self.p.modo_controle.clone();
                *self.p.config.controles.cor_do_modo_mut(&modo) = h;
            }
        }
        self.salvar().await;
        true
    }

    async fn guardar_cena(&mut self, indice: Option<usize>, c: Cena) -> bool {
        if c.nome.trim().is_empty() {
            self.avisar("A cena precisa de um nome", true);
            return false;
        }
        match indice {
            Some(i) => self.p.config.cenas[i] = c,
            None => self.p.config.cenas.push(c),
        }
        self.salvar().await;
        true
    }
}

// ---------------------------------------------------------------- desenho

fn barra(largura: u16, pct: f64, cor: Color, fundo: Color) -> Vec<Span<'static>> {
    let w = largura.max(4) as usize;
    let cheio = (pct.clamp(0.0, 1.0) * w as f64).round() as usize;
    vec![
        Span::styled("━".repeat(cheio), Style::default().fg(cor)),
        Span::styled("●", Style::default().fg(cor)),
        Span::styled("─".repeat(w.saturating_sub(cheio)), Style::default().fg(fundo)),
    ]
}

const ROTULO: u16 = 15;
const VALOR: u16 = 12;

/// Uma linha "rótulo   barra   valor".
fn linha_barra(t: &Tema, rotulo: &str, pct: f64, valor: String, largura: u16, foco: bool) -> Line<'static> {
    let est = if foco { Style::default().fg(t.destaque).add_modifier(Modifier::BOLD) } else { Style::default().fg(t.texto) };
    let r: String = rotulo.chars().take(ROTULO as usize - 1).collect();
    let pad = ROTULO as usize - r.chars().count();
    let mut spans = vec![Span::styled(format!("{r}{}", " ".repeat(pad)), est)];
    spans.extend(barra(largura.saturating_sub(ROTULO + VALOR + 1), pct, t.destaque, t.borda));
    spans.push(Span::styled(format!("{valor:>w$}", w = VALOR as usize), Style::default().fg(t.fraco)));
    Line::from(spans)
}

/// Botões lado a lado. Devolve a linha e as posições (início, largura) de cada botão.
fn botoes(t: &Tema, rotulos: &[String], cursor: Option<usize>, ativo: Option<usize>, foco: bool) -> (Line<'static>, Vec<(u16, u16)>) {
    let mut spans = Vec::new();
    let mut pos = Vec::new();
    let mut x = 0u16;
    for (i, r) in rotulos.iter().enumerate() {
        let txt = format!(" {r} ");
        let w = txt.chars().count() as u16;
        let marcado = ativo == Some(i);
        let sob = foco && cursor == Some(i);
        let est = match (marcado, sob) {
            (true, true) => Style::default().fg(Color::Black).bg(t.destaque).add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            (true, false) => Style::default().fg(Color::Black).bg(t.destaque).add_modifier(Modifier::BOLD),
            (false, true) => Style::default().fg(t.destaque).bg(t.sup).add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            (false, false) => Style::default().fg(t.texto).bg(t.sup),
        };
        spans.push(Span::styled(txt, est));
        spans.push(Span::raw(" "));
        pos.push((x, w));
        x += w + 1;
    }
    (Line::from(spans), pos)
}

/// Quebra um texto em linhas de até `w` caracteres, nas palavras.
fn quebrar(s: &str, w: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for p in s.split_whitespace() {
        let ult = out.last_mut().unwrap();
        if !ult.is_empty() && ult.chars().count() + 1 + p.chars().count() > w.max(10) {
            out.push(p.to_string());
        } else {
            if !ult.is_empty() {
                ult.push(' ');
            }
            ult.push_str(p);
        }
    }
    out
}

fn titulo_secao(t: &Tema, s: &str) -> Line<'static> {
    Line::from(Span::styled(s.to_string(), Style::default().fg(t.fraco).add_modifier(Modifier::BOLD)))
}

fn item_lista(t: &Tema, foco: bool, principal: String, detalhe: String) -> Line<'static> {
    let est = if foco { Style::default().fg(t.destaque).add_modifier(Modifier::BOLD) } else { Style::default().fg(t.texto) };
    Line::from(vec![
        Span::styled(format!("{} {principal}", if foco { "▸" } else { " " }), est),
        Span::styled(detalhe, Style::default().fg(t.fraco)),
    ])
}

impl App {
    fn idx(&self, l: Linha) -> Option<usize> {
        self.linhas().iter().position(|x| *x == l)
    }

    fn fo(&self, l: Linha) -> bool {
        self.idx(l) == Some(self.foco)
    }

    /// Coluna escolhida numa linha de botões: a de agora, se o foco está nela.
    fn sub_de(&self, l: Linha) -> usize {
        if self.fo(l) { self.sub } else { 0 }
    }

    fn desenhar(&mut self, f: &mut Frame) {
        let t = self.tema;
        self.alvos.clear();
        let area = f.area();
        let [topo, corpo, rodape] =
            Layout::vertical([Constraint::Length(3), Constraint::Min(5), Constraint::Length(1)]).areas(area);

        // abas
        let marca = "  Control Center  ";
        let mut spans = vec![Span::styled(marca, Style::default().fg(t.destaque).add_modifier(Modifier::BOLD))];
        let mut x = topo.x + marca.chars().count() as u16;
        for (i, a) in ABAS.iter().enumerate() {
            let txt = format!(" {a} ");
            let w = txt.chars().count() as u16;
            let est = if i == self.aba {
                Style::default().fg(Color::Black).bg(t.destaque).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(t.fraco)
            };
            spans.push(Span::styled(txt, est));
            spans.push(Span::raw(" "));
            self.alvos.push(Alvo { area: Rect::new(x, topo.y + 1, w, 1), foco: ABA_BASE + i, sub: None, barra: false });
            x += w + 1;
        }
        let bloco = Block::default().borders(Borders::BOTTOM).border_style(Style::default().fg(t.borda));
        f.render_widget(Paragraph::new(vec![Line::raw(""), Line::from(spans)]).block(bloco), topo);

        let miolo = corpo.inner(ratatui::layout::Margin { horizontal: 2, vertical: 1 });
        let linhas = match self.aba {
            0 => self.aba_lampadas(miolo),
            1 => self.aba_cenas(),
            2 => self.aba_telas(miolo),
            3 => self.aba_controles(miolo),
            _ => self.aba_config(miolo.width),
        };
        self.render_linhas(f, miolo, linhas);

        let (txt, cor) = match &self.aviso {
            Some((m, quando, erro)) if quando.elapsed() < Duration::from_secs(5) => (format!(" {m}"), if *erro { t.destaque } else { t.verde }),
            _ => (" Tab abas · ↑↓ escolher · ←→ ajustar · Enter ativar · ? ajuda · q fechar".to_string(), t.fraco),
        };
        f.render_widget(Paragraph::new(Span::styled(txt, Style::default().fg(cor))), rodape);

        if self.modal.is_some() {
            self.desenhar_modal(f, area);
        }
    }

    /// Desenha as linhas e registra onde cada uma fica, para o mouse. Rola para o foco ficar visível.
    fn render_linhas(&mut self, f: &mut Frame, area: Rect, linhas: Vec<Desenho>) {
        // rolagem: começa da primeira linha que deixa o foco à vista
        let alturas: Vec<u16> = linhas.iter().map(|(t, ..)| t.len() as u16).collect();
        let pos_foco = linhas.iter().position(|(_, l, ..)| *l == Some(self.foco)).unwrap_or(0);
        let mut inicio = 0;
        while inicio < pos_foco && alturas[inicio..=pos_foco].iter().sum::<u16>() > area.height {
            inicio += 1;
        }
        let mut y = area.y;
        for (texto, foco, btns, eh_barra) in linhas.into_iter().skip(inicio) {
            let h = texto.len() as u16;
            if y + h > area.y + area.height {
                break;
            }
            let r = Rect::new(area.x, y, area.width, h);
            f.render_widget(Paragraph::new(texto), r);
            if let Some(i) = foco {
                let ult = Rect::new(area.x, y + h - 1, area.width, 1);
                if btns.is_empty() {
                    self.alvos.push(Alvo { area: if eh_barra { ult } else { r }, foco: i, sub: None, barra: eh_barra });
                } else {
                    for (k, (bx, bw)) in btns.iter().enumerate() {
                        self.alvos.push(Alvo { area: Rect::new(area.x + bx, y + h - 1, *bw, 1), foco: i, sub: Some(k), barra: false });
                    }
                }
            }
            y += h;
        }
    }

    fn aba_lampadas(&self, area: Rect) -> Vec<Desenho> {
        let t = self.tema;
        let aqui: Vec<_> = self.aqui().into_iter().cloned().collect();
        if aqui.is_empty() {
            let msg: &[&str] = if self.p.config.lampadas.is_empty() {
                &["Nenhuma lâmpada ainda.", "", "Em Configurações → \"Entrar com a conta Smart Life\", escaneie o QR com o", "celular e o app busca as lâmpadas da sua conta sozinho. (tecla 5)"]
            } else {
                &["Nenhuma lâmpada nesta rede.", "", "Elas aparecem aqui quando o notebook está na mesma rede que elas."]
            };
            let linhas = msg.iter().map(|s| Line::from(Span::styled(s.to_string(), Style::default().fg(t.fraco)))).collect();
            return vec![(linhas, None, vec![], false)];
        }
        let Some(e) = self.ref_lampada() else { return vec![] };
        let w = area.width;
        let mut out: Vec<Desenho> = Vec::new();

        let acesas = aqui.iter().filter(|l| l.ligada && l.online).count();
        let estado = if e.ocupada {
            "conectando…".to_string()
        } else if !e.online {
            "sem conexão".into()
        } else if aqui.len() > 1 {
            format!("{acesas} de {} ligadas", aqui.len())
        } else if e.ligada {
            "ligada".into()
        } else {
            "apagada".into()
        };
        out.push((
            vec![Line::from(vec![
                Span::styled("Lâmpadas  ", Style::default().fg(t.texto).add_modifier(Modifier::BOLD)),
                Span::styled(estado, Style::default().fg(t.fraco)),
            ])],
            None,
            vec![],
            false,
        ));

        let mut rot = vec!["Todas".to_string()];
        rot.extend(aqui.iter().map(|l| format!("{} {}", if l.ligada && l.online { "󰛨" } else { "󰛩" }, l.nome)));
        let (ln, pos) = botoes(&t, &rot, Some(self.chip), Some(self.chip), self.fo(Linha::Chips));
        out.push((vec![Line::raw(""), ln], self.idx(Linha::Chips), pos, false));

        let rot = if e.ligada { "󰐥  Desligar" } else { "󰐥  Ligar" };
        let (ln, pos) = botoes(&t, &[rot.into()], Some(0), e.ligada.then_some(0), self.fo(Linha::Energia));
        out.push((vec![Line::raw(""), ln], self.idx(Linha::Energia), pos, false));

        out.push((
            vec![Line::raw(""), linha_barra(&t, "󰃠  Brilho", e.brilho as f64 / 100.0, format!("{}%", e.brilho), w, self.fo(Linha::Brilho))],
            self.idx(Linha::Brilho),
            vec![],
            true,
        ));

        let cor = e.modo == "colour";
        let (ln, pos) = botoes(&t, &["Branco".into(), "Cor".into()], Some(cor as usize), Some(cor as usize), self.fo(Linha::Modo));
        out.push((vec![Line::raw(""), ln], self.idx(Linha::Modo), pos, false));
        if cor {
            out.push((
                vec![linha_barra(&t, "󰏘  Matiz", e.matiz as f64 / 359.0, format!("{}°", e.matiz), w, self.fo(Linha::Matiz))],
                self.idx(Linha::Matiz),
                vec![],
                true,
            ));
            out.push((
                vec![linha_barra(&t, "   Saturação", e.saturacao as f64 / 1000.0, format!("{}%", e.saturacao / 10), w, self.fo(Linha::Saturacao))],
                self.idx(Linha::Saturacao),
                vec![],
                true,
            ));
        } else {
            let k = 2700 + (e.temperatura as u32) * (6500 - 2700) / 100;
            let nome = if e.temperatura < 34 { "Quente" } else if e.temperatura < 67 { "Neutra" } else { "Fria" };
            out.push((
                vec![linha_barra(&t, "  Temperatura", e.temperatura as f64 / 100.0, format!("{nome} {k}K"), w, self.fo(Linha::Temperatura))],
                self.idx(Linha::Temperatura),
                vec![],
                true,
            ));
        }

        let pre: Vec<String> = self.p.config.predefinicoes.iter().map(|p| format!("{} {}%", p.nome, p.brilho)).collect();
        let (ln, pos) = botoes(&t, &pre, Some(self.sub_de(Linha::Predefinicoes)), None, self.fo(Linha::Predefinicoes));
        out.push((vec![Line::raw(""), titulo_secao(&t, "Predefinições"), ln], self.idx(Linha::Predefinicoes), pos, false));

        let restante = aqui.iter().map(|l| l.timer).max().unwrap_or(0);
        let rt: Vec<String> = TIMERS.iter().map(|m| if *m == 0 { "Cancelar".into() } else { fmt_min(*m) }).collect();
        let tit = if restante > 0 { format!("Desligar em  ·  falta {}", fmt_restante(restante)) } else { "Desligar em".into() };
        let (ln, pos) = botoes(&t, &rt, Some(self.sub_de(Linha::Timer)), None, self.fo(Linha::Timer));
        out.push((vec![Line::raw(""), titulo_secao(&t, &tit), ln], self.idx(Linha::Timer), pos, false));

        if let Some((l, err)) = aqui.iter().filter(|l| !l.online).find_map(|l| l.erro.as_ref().map(|e| (l, e))) {
            out.push((
                vec![Line::raw(""), Line::from(Span::styled(format!("{}: {err}", l.nome), Style::default().fg(t.amarelo)))],
                None,
                vec![],
                false,
            ));
        }
        out
    }

    fn aba_cenas(&self) -> Vec<Desenho> {
        let t = self.tema;
        let mut out: Vec<Desenho> = vec![(vec![titulo_secao(&t, "Cenas  ·  Enter aplica · e edita · d remove")], None, vec![], false)];
        for (i, c) in self.p.config.cenas.iter().enumerate() {
            let mut partes = Vec::new();
            if let Some((b, tt)) = c.lampada {
                partes.push(format!("lâmpada {b}% · {}", if tt < 34 { "quente" } else if tt < 67 { "neutra" } else { "fria" }));
            }
            if let Some(v) = c.luz_noturna {
                partes.push(format!("luz noturna {}", if v { "liga" } else { "desliga" }));
            }
            if let Some(v) = c.tela {
                partes.push(format!("tela {v}%"));
            }
            if let Some(v) = c.monitores {
                partes.push(format!("monitores {v}%"));
            }
            let l = Linha::CenaItem(i);
            out.push((vec![item_lista(&t, self.fo(l), format!("{:<14}", c.nome), partes.join("  ·  "))], self.idx(l), vec![], false));
        }
        let (ln, pos) = botoes(&t, &["+ Nova cena".into()], Some(0), None, self.fo(Linha::NovaCena));
        out.push((vec![ln], self.idx(Linha::NovaCena), pos, false));

        out.push((vec![Line::raw(""), titulo_secao(&t, "Agenda  ·  aplica cenas sozinha (nunca acende lâmpada apagada)")], None, vec![], false));
        let lig = self.p.config.agenda.ligada;
        let rot = if lig { "󰔡  Agenda ligada" } else { "󰨙  Agenda desligada" };
        let (ln, pos) = botoes(&t, &[rot.into()], Some(0), lig.then_some(0), self.fo(Linha::AgendaLigada));
        out.push((vec![ln], self.idx(Linha::AgendaLigada), pos, false));
        for (i, it) in self.p.config.agenda.itens.iter().enumerate() {
            let l = Linha::AgendaItem(i);
            out.push((vec![item_lista(&t, self.fo(l), format!("{}  {:<14}", it.hora, it.cena), dias_txt(&it.dias))], self.idx(l), vec![], false));
        }
        let (ln, pos) = botoes(&t, &["+ Novo horário".into()], Some(0), None, self.fo(Linha::NovoHorario));
        out.push((vec![ln], self.idx(Linha::NovoHorario), pos, false));
        out
    }

    fn aba_telas(&self, area: Rect) -> Vec<Desenho> {
        let t = self.tema;
        let Some((tela, ms, luz)) = self.telas.clone() else {
            return vec![(vec![Line::from(Span::styled("Lendo as telas…", Style::default().fg(t.fraco)))], None, vec![], false)];
        };
        let mut out: Vec<Desenho> = Vec::new();
        let rot = if luz { "󰖔  Luz noturna ligada" } else { "󰖔  Luz noturna desligada" };
        let (ln, pos) = botoes(&t, &[rot.into()], Some(0), luz.then_some(0), self.fo(Linha::LuzNoturna));
        out.push((vec![ln], self.idx(Linha::LuzNoturna), pos, false));
        let tv = tela.unwrap_or(50);
        out.push((
            vec![Line::raw(""), linha_barra(&t, "󰌢  Notebook", tv as f64 / 100.0, format!("{tv}%"), area.width, self.fo(Linha::TelaNotebook))],
            self.idx(Linha::TelaNotebook),
            vec![],
            true,
        ));
        if ms.is_empty() {
            out.push((
                vec![
                    Line::raw(""),
                    Line::from(Span::styled("Nenhum monitor externo com DDC/CI. Ligue o monitor no HDMI;", Style::default().fg(t.fraco))),
                    Line::from(Span::styled("alguns precisam ativar \"DDC/CI\" no menu do próprio monitor.", Style::default().fg(t.fraco))),
                ],
                None,
                vec![],
                false,
            ));
        }
        for (i, m) in ms.iter().enumerate() {
            let v = m.brilho.unwrap_or(50);
            let nome = if m.nome.is_empty() { format!("Monitor {}", i + 1) } else { m.nome.clone() };
            let l = Linha::Monitor(i);
            out.push((
                vec![Line::raw(""), linha_barra(&t, &format!("󰍹  {nome}"), v as f64 / 100.0, format!("{v}%"), area.width, self.fo(l))],
                self.idx(l),
                vec![],
                true,
            ));
        }
        out
    }

    fn aba_controles(&self, area: Rect) -> Vec<Desenho> {
        let t = self.tema;
        let mut out: Vec<Desenho> = vec![(vec![titulo_secao(&t, "Conectados")], None, vec![], false)];
        if self.p.controles.is_empty() {
            out.push((vec![Line::from(Span::styled("Nenhum controle conectado (USB ou Bluetooth).", Style::default().fg(t.fraco)))], None, vec![], false));
        }
        for c in &self.p.controles {
            let bat = match c.bateria {
                Some(b) => format!("{} {b}%", if c.carregando { "󰂄" } else { "󰁹" }),
                None => String::new(),
            };
            let icone = if c.tipo == crate::controles::Tipo::Xbox { "󰖺" } else { "󰊴" };
            out.push((
                vec![Line::from(vec![
                    Span::styled(format!("{icone}  {:<14}", c.nome), Style::default().fg(t.texto).add_modifier(Modifier::BOLD)),
                    Span::styled(format!("{:<11}", c.conexao), Style::default().fg(t.fraco)),
                    Span::styled(bat, Style::default().fg(t.verde)),
                    Span::styled(
                        if c.emulando.is_empty() { String::new() } else { format!("   → jogos veem um {}", c.emulando) },
                        Style::default().fg(t.destaque),
                    ),
                ])],
                None,
                vec![],
                false,
            ));
        }
        let cfg = &self.p.config.controles;
        let cor_atual = cfg.cor_do_modo(&self.p.modo_controle);
        let atual = CORES.iter().position(|(_, h)| h.eq_ignore_ascii_case(cor_atual));
        let mut rot: Vec<String> = CORES.iter().map(|(n, _)| format!("● {n}")).collect();
        rot.push(format!("Outra… {}", if atual.is_none() { cor_atual } else { "" }));
        let (mut ln, pos) = botoes(&t, &rot, Some(self.sub_de(Linha::Cor)), Some(atual.unwrap_or(CORES.len())), self.fo(Linha::Cor));
        // a bolinha de cada botão na própria cor
        for (i, (_, h)) in CORES.iter().enumerate() {
            if Some(i) != atual {
                if let Some(s) = ln.spans.get_mut(i * 2) {
                    s.style = s.style.fg(hex(h).unwrap_or(t.texto));
                }
            }
        }
        let nome_modo = match self.p.modo_controle.as_str() {
            "xbox360" => "Xbox 360",
            "ds4" => "PS4",
            _ => "DualSense",
        };
        let tit = if cfg.cor_por_modo { format!("Luz no modo {nome_modo}  ·  cada modo tem a sua cor") } else { "Luz dos controles PlayStation".to_string() };
        out.push((vec![Line::raw(""), titulo_secao(&t, &tit), ln], self.idx(Linha::Cor), pos, false));
        let rot = if cfg.cor_por_modo { "󰔡  Uma cor para cada modo" } else { "󰨙  Uma cor para cada modo" };
        let (ln, pos) = botoes(&t, &[rot.into()], Some(0), cfg.cor_por_modo.then_some(0), self.fo(Linha::CorPorModo));
        out.push((vec![ln], self.idx(Linha::CorPorModo), pos, false));
        out.push((
            vec![linha_barra(&t, "  Intensidade", cfg.intensidade as f64 / 100.0, format!("{}%", cfg.intensidade), area.width, self.fo(Linha::Intensidade))],
            self.idx(Linha::Intensidade),
            vec![],
            true,
        ));
        let rot = if cfg.leds_jogador { "󰔡  LED de jogador aceso" } else { "󰨙  LED de jogador aceso" };
        let (ln, pos) = botoes(&t, &[rot.into()], Some(0), cfg.leds_jogador.then_some(0), self.fo(Linha::LedsJogador));
        out.push((vec![ln], self.idx(Linha::LedsJogador), pos, false));

        let ie = EMULACOES.iter().position(|(k, _)| *k == cfg.emulacao).unwrap_or(0);
        let rot: Vec<String> = EMULACOES.iter().map(|(_, n)| n.to_string()).collect();
        let (ln, pos) = botoes(&t, &rot, Some(ie), Some(ie), self.fo(Linha::Emulacao));
        out.push((vec![Line::raw(""), titulo_secao(&t, "Emulação  ·  no DualSense: segure Mute + ↑ DualSense · ← Xbox 360 · → PS4 · ↓ automático"), ln], self.idx(Linha::Emulacao), pos, false));
        let rot = if cfg.automatico { "󰔡  Automático por jogo" } else { "󰨙  Automático por jogo" };
        let (ln, pos) = botoes(&t, &[rot.into()], Some(0), cfg.automatico.then_some(0), self.fo(Linha::Automatico));
        out.push((vec![ln], self.idx(Linha::Automatico), pos, false));
        if cfg.automatico {
            let regras: Vec<(String, String)> = cfg.por_jogo.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
            if regras.is_empty() {
                out.push((vec![Line::from(Span::styled("  Abra o jogo uma vez: ele aparece aqui embaixo para escolher a emulação.", Style::default().fg(t.fraco)))], None, vec![], false));
            }
            for (i, (classe, modo)) in regras.iter().enumerate() {
                let l = Linha::Regra(i);
                let m = EMULACOES.iter().find(|(k, _)| k == modo).map(|(_, n)| *n).unwrap_or("Nenhuma");
                let nome: String = self.titulo_de(classe).chars().take(30).collect();
                out.push((vec![item_lista(&t, self.fo(l), format!("{nome:<32}"), format!("◂ {m} ▸   (d remove)"))], self.idx(l), vec![], false));
            }
            let rec = self.recentes_sem_regra();
            if !rec.is_empty() {
                out.push((vec![titulo_secao(&t, "  Usados há pouco  ·  Enter cria a regra")], None, vec![], false));
            }
            for (i, j) in rec.iter().enumerate() {
                let l = Linha::Recente(i);
                let nome: String = if j.titulo.is_empty() { j.classe.clone() } else { j.titulo.chars().take(30).collect() };
                out.push((vec![item_lista(&t, self.fo(l), format!("+ {nome:<30}"), j.classe.clone())], self.idx(l), vec![], false));
            }
        }
        if self.idx(Linha::PermissaoLuz).is_some() {
            let (ln, pos) = botoes(&t, &["󰌾  Permitir mudar a luz (pede a senha uma vez)".into()], Some(0), None, self.fo(Linha::PermissaoLuz));
            out.push((vec![Line::raw(""), ln], self.idx(Linha::PermissaoLuz), pos, false));
        }
        out
    }

    fn aba_config(&self, largura: u16) -> Vec<Desenho> {
        let t = self.tema;
        let mut out: Vec<Desenho> = vec![(vec![titulo_secao(&t, "Conta Smart Life")], None, vec![], false)];
        let rot = if self.p.config.lampadas.is_empty() {
            "󰄀  Entrar com a conta Smart Life (QR code)"
        } else {
            "󰄀  Buscar lâmpadas novas na conta (QR code)"
        };
        let (ln, pos) = botoes(&t, &[rot.into()], Some(0), None, self.fo(Linha::Conta));
        out.push((vec![ln], self.idx(Linha::Conta), pos, false));

        out.push((vec![Line::raw(""), titulo_secao(&t, "Lâmpadas  ·  Enter renomeia · b Bluetooth · t testa Bluetooth · d remove")], None, vec![], false));
        for (i, l) in self.p.config.lampadas.iter().enumerate() {
            let e = self.p.lampadas.iter().find(|e| e.id == l.id);
            let onde = if l.ip.is_empty() { "procurando na rede…".to_string() } else { format!("{} · v{}", l.ip, l.version) };
            let ble = if l.ble_mac.is_empty() { "" } else { " · 󰂯" };
            let rede = match e {
                Some(e) if e.nesta_rede && e.online => "online",
                Some(e) if e.nesta_rede => "sem resposta",
                _ => "outra rede",
            };
            let k = Linha::LampadaCfg(i);
            out.push((vec![item_lista(&t, self.fo(k), format!("{:<16}", l.nome), format!("{onde}{ble}  ·  {rede}"))], self.idx(k), vec![], false));
        }
        if self.p.config.lampadas.is_empty() {
            out.push((vec![Line::from(Span::styled("  nenhuma ainda", Style::default().fg(t.fraco)))], None, vec![], false));
        }
        let (ln, pos) = botoes(&t, &["󰍉  Procurar na rede agora".into()], Some(0), None, self.fo(Linha::Procurar));
        out.push((vec![ln], self.idx(Linha::Procurar), pos, false));

        out.push((vec![Line::raw(""), titulo_secao(&t, "Sistema")], None, vec![], false));
        let fw_ok = self.p.avisos.iter().all(|a| !a.contains("firewall"));
        let rot = if fw_ok { "󰒘  Firewall liberado para as lâmpadas" } else { "󰒙  Liberar as lâmpadas no firewall (pede a senha)" };
        let (ln, pos) = botoes(&t, &[rot.into()], Some(0), fw_ok.then_some(0), self.fo(Linha::Firewall));
        out.push((vec![ln], self.idx(Linha::Firewall), pos, false));
        let (ln, pos) = botoes(&t, &["󰒓  Iniciar o serviço junto com o sistema".into()], Some(0), None, self.fo(Linha::IniciarComSistema));
        out.push((vec![ln], self.idx(Linha::IniciarComSistema), pos, false));
        for a in &self.p.avisos {
            let linhas = quebrar(a, largura.saturating_sub(4) as usize)
                .into_iter()
                .map(|l| Line::from(Span::styled(format!("  {l}"), Style::default().fg(t.amarelo))))
                .collect();
            out.push((linhas, None, vec![], false));
        }
        out
    }

    fn desenhar_modal(&mut self, f: &mut Frame, area: Rect) {
        let t = self.tema;
        let caixa = |w: u16, h: u16| {
            let w = w.min(area.width.saturating_sub(2));
            let h = h.min(area.height.saturating_sub(2));
            Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
        };
        let bloco = |titulo: &str| {
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(t.destaque))
                .title(Span::styled(format!(" {titulo} "), Style::default().fg(t.destaque).add_modifier(Modifier::BOLD)))
        };
        let fraco = |s: &str| Line::from(Span::styled(s.to_string(), Style::default().fg(t.fraco)));
        let campo = |foco: bool, k: &str, largura: usize, v: String| {
            let est = if foco { Style::default().fg(t.destaque).add_modifier(Modifier::BOLD) } else { Style::default().fg(t.texto) };
            Line::from(vec![Span::styled(format!("{} {k:<largura$}", if foco { "▸" } else { " " }), est), Span::styled(v, Style::default().fg(t.fraco))])
        };
        match &self.modal {
            Some(Modal::Texto { titulo, dica, valor, .. }) => {
                let r = caixa(72, 9);
                f.render_widget(Clear, r);
                let txt = vec![
                    fraco(dica),
                    Line::raw(""),
                    Line::from(vec![Span::styled(format!(" {valor}"), Style::default().fg(t.texto).bg(t.sup)), Span::styled("▏", Style::default().fg(t.destaque))]),
                    Line::raw(""),
                    fraco("Enter confirma · Esc cancela"),
                ];
                f.render_widget(Paragraph::new(txt).wrap(Wrap { trim: false }).block(bloco(titulo)), r);
            }
            Some(Modal::Login) => {
                let login = self.p.login.clone().unwrap_or_default();
                let mut linhas: Vec<Line> = Vec::new();
                if !login.qr.is_empty() {
                    if let Ok(code) = qrcode::QrCode::new(login.qr.as_bytes()) {
                        // QR claro sobre escuro invertido: módulos escuros em preto num fundo branco, como o celular espera
                        let s = code
                            .render::<qrcode::render::unicode::Dense1x2>()
                            .dark_color(qrcode::render::unicode::Dense1x2::Dark)
                            .light_color(qrcode::render::unicode::Dense1x2::Light)
                            .quiet_zone(true)
                            .build();
                        for l in s.lines() {
                            linhas.push(Line::from(Span::styled(l.to_string(), Style::default().fg(Color::Black).bg(Color::White))).alignment(Alignment::Center));
                        }
                    }
                    linhas.push(Line::raw(""));
                }
                let cor = if login.erro { t.destaque } else if login.terminado { t.verde } else { t.texto };
                linhas.push(Line::from(Span::styled(login.mensagem.clone(), Style::default().fg(cor))).alignment(Alignment::Center));
                linhas.push(Line::raw(""));
                linhas.push(fraco(if login.terminado { "Enter fecha" } else { "Esc cancela" }).alignment(Alignment::Center));
                let h = linhas.len() as u16 + 2;
                let r = caixa(72, h);
                f.render_widget(Clear, r);
                f.render_widget(Paragraph::new(linhas).wrap(Wrap { trim: false }).block(bloco("Conta Smart Life")), r);
            }
            Some(Modal::Cena { c, campo: atual, .. }) => {
                let r = caixa(72, 11);
                f.render_widget(Clear, r);
                let op = |v: Option<u8>| v.map(|x| format!("{x}%")).unwrap_or("não mexe".into());
                let nome = if *atual == 0 { format!("{}▏", c.nome) } else { c.nome.clone() };
                let campos = [
                    ("Nome", nome),
                    ("Lâmpada: brilho", c.lampada.map(|(b, _)| format!("{b}%")).unwrap_or("não mexe".into())),
                    ("Lâmpada: temperatura", c.lampada.map(|(_, x)| format!("{x}  (0 quente · 100 fria)")).unwrap_or("—".into())),
                    ("Luz noturna", c.luz_noturna.map(|v| if v { "liga" } else { "desliga" }.to_string()).unwrap_or("não mexe".into())),
                    ("Tela do notebook", op(c.tela)),
                    ("Monitores externos", op(c.monitores)),
                ];
                let mut txt: Vec<Line> = campos.iter().enumerate().map(|(i, (k, v))| campo(i == *atual, k, 22, v.clone())).collect();
                txt.push(Line::raw(""));
                txt.push(fraco("↑↓ campo · ←→ muda (Shift: mais) · Del = \"não mexe\""));
                txt.push(fraco("Enter salva · Esc cancela"));
                f.render_widget(Paragraph::new(txt).wrap(Wrap { trim: false }).block(bloco("Cena")), r);
            }
            Some(Modal::Agenda { item, campo: atual, .. }) => {
                let r = caixa(72, 9);
                f.render_widget(Clear, r);
                let campos = [("Hora", item.hora.clone()), ("Cena", item.cena.clone()), ("Dias", dias_txt(&item.dias))];
                let mut txt: Vec<Line> = campos.iter().enumerate().map(|(i, (k, v))| campo(i == *atual, k, 8, v.clone())).collect();
                txt.push(Line::raw(""));
                txt.push(fraco("Hora: ←→ 15 min (Shift: 1 h) · Cena: ←→"));
                txt.push(fraco("Dias: teclas 0-6 marcam (0 = domingo), a = todos"));
                txt.push(fraco("Enter salva · Esc cancela"));
                f.render_widget(Paragraph::new(txt).wrap(Wrap { trim: false }).block(bloco("Horário")), r);
            }
            Some(Modal::Confirmar { pergunta, .. }) => {
                let r = caixa(56, 6);
                f.render_widget(Clear, r);
                let txt = vec![Line::from(pergunta.clone()), Line::raw(""), fraco("s confirma · n/Esc cancela")];
                f.render_widget(Paragraph::new(txt).wrap(Wrap { trim: false }).block(bloco("Confirmar")), r);
            }
            Some(Modal::Ajuda) => {
                let r = caixa(70, 12);
                f.render_widget(Clear, r);
                let l = |a: &str, b: &str| Line::from(vec![Span::styled(format!("{a:<20}"), Style::default().fg(t.destaque)), Span::raw(b.to_string())]);
                let txt = vec![
                    l("Tab / 1-5", "troca de aba"),
                    l("↑ ↓", "escolhe a linha"),
                    l("← →", "ajusta (Shift: passos maiores)"),
                    l("Enter", "ativa"),
                    l("Espaço (Lâmpadas)", "liga/desliga de qualquer linha"),
                    l("Mouse", "clique em tudo; a rodinha ajusta as barras"),
                    l("q / Esc", "fecha"),
                    Line::raw(""),
                    fraco("Pela barra: clique abre o painel, botão direito liga/desliga."),
                    fraco("No terminal: control-center alternar | ligar | desligar | cena NOME"),
                ];
                f.render_widget(Paragraph::new(txt).block(bloco("Atalhos")), r);
            }
            None => {}
        }
    }
}

// ---------------------------------------------------------------- entrada

impl App {
    async fn tecla(&mut self, k: KeyEvent) {
        if k.kind != KeyEventKind::Press {
            return;
        }
        if self.modal.is_some() {
            self.tecla_modal(k).await;
            return;
        }
        let linhas = self.linhas();
        let atual = linhas.get(self.foco).copied();
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => self.sair = true,
            KeyCode::Char('?') => self.modal = Some(Modal::Ajuda),
            KeyCode::Tab => self.trocar_aba((self.aba + 1) % ABAS.len()).await,
            KeyCode::BackTab => self.trocar_aba((self.aba + ABAS.len() - 1) % ABAS.len()).await,
            KeyCode::Char(c @ '1'..='5') => self.trocar_aba(c as usize - '1' as usize).await,
            KeyCode::Up | KeyCode::Char('k') => {
                self.foco = self.foco.saturating_sub(1);
                self.sub = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.foco = (self.foco + 1).min(linhas.len().saturating_sub(1));
                self.sub = 0;
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if let Some(l) = atual {
                    self.ajustar(l, -1, shift).await;
                }
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(l) = atual {
                    self.ajustar(l, 1, shift).await;
                }
            }
            KeyCode::Enter => {
                if let Some(l) = atual {
                    self.ativar(l).await;
                }
            }
            KeyCode::Char(' ') => {
                if self.aba == 0 && !matches!(atual, Some(Linha::Predefinicoes | Linha::Timer)) {
                    self.ativar(Linha::Energia).await;
                } else if let Some(l) = atual {
                    self.ativar(l).await;
                }
            }
            KeyCode::Delete => {
                if let Some(l) = atual {
                    self.tecla_linha(l, 'd').await;
                }
            }
            KeyCode::Char(c) => {
                if let Some(l) = atual {
                    self.tecla_linha(l, c).await;
                }
            }
            _ => {}
        }
    }

    async fn trocar_aba(&mut self, a: usize) {
        self.aba = a;
        self.foco = 0;
        self.sub = 0;
        if a == 2 {
            self.ler_telas().await;
        }
    }

    async fn tecla_modal(&mut self, k: KeyEvent) {
        let Some(modal) = self.modal.take() else { return };
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let d: i32 = match k.code {
            KeyCode::Left => -1,
            KeyCode::Right => 1,
            _ => 0,
        };
        match modal {
            Modal::Ajuda => {}
            Modal::Texto { titulo, dica, mut valor, destino } => match k.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    if !self.texto_pronto(&destino, &valor).await && self.modal.is_none() {
                        self.modal = Some(Modal::Texto { titulo, dica, valor, destino });
                    }
                }
                KeyCode::Backspace => {
                    valor.pop();
                    self.modal = Some(Modal::Texto { titulo, dica, valor, destino });
                }
                KeyCode::Char(c) => {
                    valor.push(c);
                    self.modal = Some(Modal::Texto { titulo, dica, valor, destino });
                }
                _ => self.modal = Some(Modal::Texto { titulo, dica, valor, destino }),
            },
            Modal::Login => {
                let terminado = self.p.login.as_ref().is_none_or(|l| l.terminado);
                match k.code {
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                        if !terminado {
                            self.pedir(Pedido::CancelarLogin).await;
                        } else if self.p.config.lampadas.iter().any(|_| true) {
                            self.aba = 0;
                            self.foco = 0;
                        }
                    }
                    _ => self.modal = Some(Modal::Login),
                }
            }
            Modal::Confirmar { pergunta, acao } => match k.code {
                KeyCode::Char('s') | KeyCode::Char('S') | KeyCode::Enter => self.confirmar(acao).await,
                KeyCode::Char('n') | KeyCode::Esc => {}
                _ => self.modal = Some(Modal::Confirmar { pergunta, acao }),
            },
            Modal::Cena { indice, mut c, mut campo } => {
                let p = if shift { 10 } else { 5 };
                match k.code {
                    KeyCode::Esc => return,
                    KeyCode::Up => campo = campo.saturating_sub(1),
                    KeyCode::Down | KeyCode::Tab => campo = (campo + 1).min(5),
                    KeyCode::Enter => {
                        if !self.guardar_cena(indice, c.clone()).await {
                            self.modal = Some(Modal::Cena { indice, c, campo: 0 });
                        }
                        return;
                    }
                    KeyCode::Delete => match campo {
                        1 | 2 => c.lampada = None,
                        3 => c.luz_noturna = None,
                        4 => c.tela = None,
                        5 => c.monitores = None,
                        _ => {}
                    },
                    KeyCode::Backspace if campo == 0 => {
                        c.nome.pop();
                    }
                    KeyCode::Char(ch) if campo == 0 => c.nome.push(ch),
                    _ if d != 0 => match campo {
                        1 => {
                            let (b, tt) = c.lampada.unwrap_or((50, 50));
                            c.lampada = Some(((b as i32 + d * p).clamp(1, 100) as u8, tt));
                        }
                        2 => {
                            let (b, tt) = c.lampada.unwrap_or((50, 50));
                            c.lampada = Some((b, (tt as i32 + d * p).clamp(0, 100) as u8));
                        }
                        3 => c.luz_noturna = Some(d > 0),
                        4 => c.tela = Some((c.tela.unwrap_or(50) as i32 + d * p).clamp(1, 100) as u8),
                        5 => c.monitores = Some((c.monitores.unwrap_or(50) as i32 + d * p).clamp(0, 100) as u8),
                        _ => {}
                    },
                    _ => {}
                }
                self.modal = Some(Modal::Cena { indice, c, campo });
            }
            Modal::Agenda { indice, mut item, mut campo } => {
                match k.code {
                    KeyCode::Esc => return,
                    KeyCode::Up => campo = campo.saturating_sub(1),
                    KeyCode::Down | KeyCode::Tab => campo = (campo + 1).min(2),
                    KeyCode::Enter => {
                        match indice {
                            Some(i) => self.p.config.agenda.itens[i] = item,
                            None => self.p.config.agenda.itens.push(item),
                        }
                        self.p.config.agenda.itens.sort_by(|a, b| a.hora.cmp(&b.hora));
                        // marcar um horário liga a agenda: senão ele não faria nada
                        self.p.config.agenda.ligada = true;
                        self.salvar().await;
                        return;
                    }
                    KeyCode::Char('a') if campo == 2 => item.dias.clear(),
                    KeyCode::Char(ch @ '0'..='6') if campo == 2 => {
                        let n = ch as u8 - b'0';
                        if let Some(p) = item.dias.iter().position(|x| *x == n) {
                            item.dias.remove(p);
                        } else {
                            item.dias.push(n);
                            item.dias.sort();
                        }
                    }
                    _ if d != 0 && campo == 0 => {
                        let (h, m) = item.hora.split_once(':').unwrap_or(("22", "00"));
                        let min = h.parse::<i32>().unwrap_or(22) * 60 + m.parse::<i32>().unwrap_or(0);
                        let n = (min + d * if shift { 60 } else { 15 }).rem_euclid(24 * 60);
                        item.hora = format!("{:02}:{:02}", n / 60, n % 60);
                    }
                    _ if d != 0 && campo == 1 => {
                        let cenas: Vec<String> = self.p.config.cenas.iter().map(|c| c.nome.clone()).collect();
                        if !cenas.is_empty() {
                            let i = cenas.iter().position(|c| *c == item.cena).unwrap_or(0) as i32;
                            item.cena = cenas[(i + d).rem_euclid(cenas.len() as i32) as usize].clone();
                        }
                    }
                    _ => {}
                }
                self.modal = Some(Modal::Agenda { indice, item, campo });
            }
        }
    }

    async fn mouse(&mut self, m: MouseEvent) {
        if self.modal.is_some() {
            if matches!(m.kind, MouseEventKind::Down(_)) && matches!(self.modal, Some(Modal::Ajuda)) {
                self.modal = None;
            }
            return;
        }
        let dentro = |a: &Alvo| m.column >= a.area.x && m.column < a.area.x + a.area.width && m.row >= a.area.y && m.row < a.area.y + a.area.height;
        let Some(alvo) = self.alvos.iter().find(|a| dentro(a)).cloned() else { return };
        if alvo.foco >= ABA_BASE {
            if let MouseEventKind::Down(MouseButton::Left) = m.kind {
                self.trocar_aba(alvo.foco - ABA_BASE).await;
            }
            return;
        }
        let Some(l) = self.linhas().get(alvo.foco).copied() else { return };
        match m.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollRight if alvo.barra => {
                self.foco = alvo.foco;
                self.ajustar(l, 1, false).await;
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollLeft if alvo.barra => {
                self.foco = alvo.foco;
                self.ajustar(l, -1, false).await;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.foco = alvo.foco;
                if alvo.barra {
                    // o valor é a posição do clique (a barra começa depois do rótulo)
                    let ini = alvo.area.x + ROTULO;
                    let w = alvo.area.width.saturating_sub(ROTULO + VALOR + 1).max(1);
                    let pct = (m.column.saturating_sub(ini) as f64 / w as f64).clamp(0.0, 1.0);
                    self.definir_barra(l, pct).await;
                } else if let Some(s) = alvo.sub {
                    self.sub = s;
                    match l {
                        Linha::Chips => self.chip = s,
                        Linha::Modo => {
                            let cor = self.ref_lampada().map(|e| e.modo == "colour").unwrap_or(false);
                            if (s == 1) != cor {
                                self.ajustar(l, 1, false).await;
                            }
                        }
                        Linha::Emulacao => {
                            self.p.config.controles.emulacao = EMULACOES[s].0.into();
                            self.salvar().await;
                        }
                        _ => self.ativar(l).await,
                    }
                } else {
                    self.ativar(l).await;
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                self.foco = alvo.foco;
                self.tecla_linha(l, 'e').await;
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- laço principal

pub async fn rodar() -> Result<()> {
    let mut cli = Cliente::conectar().await?;
    let p = match cli.pedir(&Pedido::Painel).await? {
        Resposta::Painel(p) => *p,
        _ => anyhow::bail!("resposta inesperada do serviço"),
    };
    let (telas_tx, telas_rx) = mpsc::unbounded_channel();
    let mut app = App {
        cli,
        p,
        tema: tema(),
        aba: 0,
        foco: 0,
        sub: 0,
        chip: 0,
        modal: None,
        aviso: None,
        alvos: Vec::new(),
        telas: None,
        telas_lidas: None,
        telas_tx,
        sair: false,
    };
    // sem lâmpada nenhuma, abre direto nas configurações
    if app.p.config.lampadas.is_empty() {
        app.aba = 4;
    }
    let mut term = ratatui::init();
    execute!(std::io::stdout(), EnableMouseCapture)?;
    let r = laco(&mut term, &mut app, telas_rx).await;
    execute!(std::io::stdout(), DisableMouseCapture).ok();
    ratatui::restore();
    r
}

async fn laco(term: &mut DefaultTerminal, app: &mut App, mut telas_rx: mpsc::UnboundedReceiver<(Option<u8>, Vec<Monitor>, bool)>) -> Result<()> {
    // a leitura do terminal bloqueia: fica numa thread própria
    let (tx, mut rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if tx.send(ev).is_err() {
                break;
            }
        }
    });
    let mut tique = tokio::time::interval(Duration::from_millis(1000));
    while !app.sair {
        term.draw(|f| app.desenhar(f))?;
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(Event::Key(k)) => app.tecla(k).await,
                Some(Event::Mouse(m)) => app.mouse(m).await,
                Some(_) => {}
                None => break,
            },
            _ = tique.tick() => app.atualizar().await,
            Some(t) = telas_rx.recv() => app.telas = Some(t),
        }
    }
    Ok(())
}
