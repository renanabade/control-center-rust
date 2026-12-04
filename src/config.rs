//! Configuração: um arquivo só, `~/.config/control-center/config.json`, editado pelo próprio app.
//! Fica com permissão 600 porque guarda as chaves das lâmpadas.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub fn pasta() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("control-center")
}

pub fn arquivo() -> PathBuf {
    pasta().join("config.json")
}

pub fn socket() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("control-center.sock")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// User Code do Smart Life, para não precisar digitar de novo ao buscar lâmpadas novas.
    pub user_code: String,
    pub lampadas: Vec<LampadaCfg>,
    pub cenas: Vec<Cena>,
    pub agenda: Agenda,
    pub predefinicoes: Vec<Predefinicao>,
    pub controles: Controles,
    pub perifericos: Perifericos,
    pub api: Api,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LampadaCfg {
    pub id: String,
    pub nome: String,
    pub local_key: String,
    /// vazio: o app acha sozinho pelo aviso UDP da lâmpada
    pub ip: String,
    pub version: f64,
    pub ble_mac: String,
    /// redes (MAC do roteador) onde ela mora. Ausente: ainda não se sabe.
    pub redes: Option<Vec<String>>,
    pub categoria: String,
    pub dps: std::collections::BTreeMap<String, String>,
}

/// Brilho e temperatura de um toque, como "Noite 1%" ou "Foco 100%".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Predefinicao {
    pub nome: String,
    pub brilho: u8,
    pub temperatura: u8,
}

pub fn predefinicoes_padrao() -> Vec<Predefinicao> {
    let p = |nome: &str, brilho, temperatura| Predefinicao { nome: nome.into(), brilho, temperatura };
    vec![p("Noite", 1, 0), p("Relaxar", 35, 15), p("Padrão", 50, 50), p("Foco", 100, 100)]
}

/// Uma cena ajusta várias coisas de uma vez. Cada parte é opcional.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Cena {
    pub nome: String,
    /// brilho e temperatura das lâmpadas (nunca acende uma apagada: fica combinado para o próximo "ligar")
    pub lampada: Option<(u8, u8)>,
    /// luz noturna: Some(true) liga, Some(false) desliga
    pub luz_noturna: Option<bool>,
    /// brilho dos monitores externos, em %
    pub monitores: Option<u8>,
    /// brilho da tela do notebook, em %
    pub tela: Option<u8>,
}

pub fn cenas_padrao() -> Vec<Cena> {
    vec![
        Cena { nome: "Trabalho".into(), lampada: Some((100, 70)), luz_noturna: Some(false), monitores: Some(80), tela: Some(70) },
        Cena { nome: "Noite".into(), lampada: Some((10, 0)), luz_noturna: Some(true), monitores: Some(30), tela: Some(30) },
        Cena { nome: "Filme".into(), lampada: Some((5, 10)), luz_noturna: None, monitores: Some(60), tela: None },
    ]
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Agenda {
    pub ligada: bool,
    pub itens: Vec<ItemAgenda>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ItemAgenda {
    /// "HH:MM"
    pub hora: String,
    pub cena: String,
    /// 0 = domingo ... 6 = sábado. Vazio: todos os dias.
    #[serde(default)]
    pub dias: Vec<u8>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Controles {
    /// cor da luz dos controles PlayStation, "#rrggbb"
    pub cor: String,
    /// 0-100
    pub intensidade: u8,
    /// "nenhuma", "xbox360" ou "ds4"
    pub emulacao: String,
    /// modo automático: troca a emulação conforme o jogo em foco
    pub automatico: bool,
    /// classe da janela (ou id do jogo da Steam) → emulação
    pub por_jogo: std::collections::BTreeMap<String, String>,
    /// uma cor para cada modo (a de `cor` vale no DualSense puro)
    pub cor_por_modo: bool,
    pub cor_xbox360: String,
    pub cor_ps4: String,
    /// LED de jogador (o do meio) aceso
    pub leds_jogador: bool,
}

impl Controles {
    /// A cor da barra no modo dado ("nenhuma", "xbox360", "ds4").
    pub fn cor_do_modo(&self, modo: &str) -> &str {
        match (self.cor_por_modo, modo) {
            (true, "xbox360") => &self.cor_xbox360,
            (true, "ds4") => &self.cor_ps4,
            _ => &self.cor,
        }
    }

    pub fn cor_do_modo_mut(&mut self, modo: &str) -> &mut String {
        match (self.cor_por_modo, modo) {
            (true, "xbox360") => &mut self.cor_xbox360,
            (true, "ds4") => &mut self.cor_ps4,
            _ => &mut self.cor,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Perifericos {
    pub ligado: bool,
    /// a luz do mouse e do teclado segue a cor dos controles
    pub seguir_controle: bool,
    pub cor: String,
    /// outros mouses Razer de mesmo protocolo: "1532:0084:3F" (fabricante, produto e transaction id)
    pub mouses_extra: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Api {
    pub ligada: bool,
    pub porta: u16,
    /// token de acesso (gerado pelo app)
    pub token: String,
}

impl Config {
    pub fn carregar() -> Result<Config> {
        let f = arquivo();
        if !f.exists() {
            return Ok(Config::nova());
        }
        let texto = std::fs::read_to_string(&f).with_context(|| format!("ler {}", f.display()))?;
        let mut c: Config = serde_json::from_str(&texto).with_context(|| format!("{} inválido", f.display()))?;
        c.completar();
        Ok(c)
    }

    pub fn nova() -> Config {
        let mut c = Config::default();
        c.completar();
        c
    }

    /// Preenche o que falta com os padrões (arquivo novo, ou de uma versão mais antiga).
    fn completar(&mut self) {
        if self.predefinicoes.is_empty() {
            self.predefinicoes = predefinicoes_padrao();
        }
        if self.cenas.is_empty() {
            self.cenas = cenas_padrao();
        }
        if self.controles.cor.is_empty() {
            self.controles.cor = "#e5383b".into();
        }
        if self.controles.intensidade == 0 {
            self.controles.intensidade = 100;
        }
        if self.controles.cor_xbox360.is_empty() {
            self.controles.cor_xbox360 = "#00c040".into();
        }
        if self.controles.cor_ps4.is_empty() {
            self.controles.cor_ps4 = "#ff2020".into();
        }
        if self.controles.emulacao.is_empty() {
            self.controles.emulacao = "nenhuma".into();
        }
        if self.perifericos.cor.is_empty() {
            self.perifericos.cor = "#e5383b".into();
        }
        if self.api.porta == 0 {
            self.api.porta = 8787;
        }
        for l in &mut self.lampadas {
            if l.version == 0.0 {
                l.version = 3.3;
            }
        }
    }

    /// Grava de forma atômica (arquivo temporário + rename) e com permissão 600.
    pub fn salvar(&self) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(pasta())?;
        let tmp = pasta().join("config.json.tmp");
        let mut f = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&tmp)?;
        f.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, arquivo())?;
        Ok(())
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn arquivo_vazio_vira_padroes() {
        let c: Config = serde_json::from_str("{}").unwrap();
        let mut c = c;
        c.completar();
        assert_eq!(c.predefinicoes.len(), 4);
        assert_eq!(c.cenas.len(), 3);
        assert_eq!(c.controles.emulacao, "nenhuma");
        assert_eq!(c.api.porta, 8787);
    }

    #[test]
    fn ida_e_volta() {
        let c = Config::nova();
        let s = serde_json::to_string(&c).unwrap();
        let mut d: Config = serde_json::from_str(&s).unwrap();
        d.completar();
        assert_eq!(c, d);
    }
}
