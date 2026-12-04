//! As lâmpadas: estado de cada uma, comandos, e quais moram na rede em que o notebook está.
//!
//! DPs padrão: 20 liga/desliga, 21 modo, 22 brilho (10-1000), 23 temperatura (0-1000), 24 cor HSV em hexa,
//! 26 timer (segundos até inverter o estado).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::{Mutex, RwLock};

use crate::config::LampadaCfg;
use crate::tuya::proto::{self, Opcoes, CMD_CONTROL, CMD_DP_QUERY};

/// O que o painel mostra de uma lâmpada.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Estado {
    pub id: String,
    pub nome: String,
    pub ligada: bool,
    pub online: bool,
    /// 1-100
    pub brilho: u8,
    /// 0 (quente) - 100 (fria)
    pub temperatura: u8,
    /// "white" ou "colour"
    pub modo: String,
    /// 0-359
    pub matiz: u16,
    /// 0-1000
    pub saturacao: u16,
    /// segundos até desligar (0 = sem timer)
    pub timer: u32,
    pub ocupada: bool,
    pub erro: Option<String>,
    pub nesta_rede: bool,
    pub tem_ble: bool,
    pub tem_chave: bool,
    pub ip: String,
}

struct Interno {
    est: Estado,
    timer_lido: Instant,
    /// brilho/temperatura combinados pela última cena, para o próximo "ligar"
    pendente: Option<(u8, u8)>,
    /// leituras feitas até aqui ignoram o estado: um comando acabou de sair e a lâmpada ainda não refletiu
    protegido_ate: Instant,
}

pub struct Lampada {
    pub cfg: RwLock<LampadaCfg>,
    int: Mutex<Interno>,
    /// uma conversa por vez com cada lâmpada
    fala: Mutex<()>,
    /// cada ajuste ganha um número: só o mais recente é enviado (uma rajada do slider vira poucos envios)
    geracao: AtomicU64,
}

fn dps(m: Value) -> Map<String, Value> {
    let mut o = Map::new();
    o.insert("dps".into(), m);
    o
}

fn white_dps(b: u8, t: u8) -> Value {
    json!({ "21": "white", "22": (b.clamp(1, 100) as u32 * 10).max(10), "23": t.min(100) as u32 * 10 })
}

fn hsv_hex(h: u16, s: u16, b: u8) -> String {
    format!("{:04x}{:04x}{:04x}", h % 360, s.min(1000), (b.clamp(1, 100) as u32 * 10).max(10))
}

fn num(v: Option<&Value>, padrao: i64) -> i64 {
    v.and_then(|v| v.as_f64()).map(|f| f as i64).unwrap_or(padrao)
}

impl Lampada {
    pub fn new(cfg: LampadaCfg) -> Arc<Self> {
        let est = Estado {
            id: cfg.id.clone(),
            nome: if cfg.nome.is_empty() { "Lâmpada".into() } else { cfg.nome.clone() },
            brilho: 50,
            temperatura: 50,
            modo: "white".into(),
            matiz: 30,
            saturacao: 1000,
            online: true,
            ..Default::default()
        };
        Arc::new(Lampada {
            cfg: RwLock::new(cfg),
            int: Mutex::new(Interno { est, timer_lido: Instant::now(), pendente: None, protegido_ate: Instant::now() }),
            fala: Mutex::new(()),
            geracao: AtomicU64::new(0),
        })
    }

    pub async fn id(&self) -> String {
        self.cfg.read().await.id.clone()
    }

    pub async fn estado(&self) -> Estado {
        let cfg = self.cfg.read().await.clone();
        let i = self.int.lock().await;
        let mut e = i.est.clone();
        e.nome = if cfg.nome.is_empty() { "Lâmpada".into() } else { cfg.nome.clone() };
        e.ip = cfg.ip.clone();
        e.tem_ble = crate::tuya::ble::ler_mac(&cfg.ble_mac).is_some();
        e.tem_chave = cfg.local_key.len() == 16;
        if e.ligada && e.timer > 0 {
            e.timer = e.timer.saturating_sub(i.timer_lido.elapsed().as_secs() as u32);
        } else {
            e.timer = 0;
        }
        e
    }

    async fn chamar(&self, cmd: u32, extra: Map<String, Value>, op: Opcoes) -> Result<Value, String> {
        let cfg = self.cfg.read().await.clone();
        if cfg.ip.is_empty() {
            let msg = "Ainda não encontrei esta lâmpada na rede. Ela está na energia e com o Wi-Fi acordado?".to_string();
            let mut i = self.int.lock().await;
            i.est.online = false;
            i.est.erro = Some(msg.clone());
            return Err(msg);
        }
        let _vez = self.fala.lock().await;
        match proto::chamar(&cfg.ip, &cfg.id, &cfg.local_key, cfg.version, cmd, extra, op).await {
            Ok(v) => {
                let mut i = self.int.lock().await;
                i.est.online = true;
                i.est.erro = None;
                Ok(v)
            }
            Err(f) => {
                let msg = f.to_string();
                self.int.lock().await.est.erro = Some(msg.clone());
                Err(msg)
            }
        }
    }

    async fn marcar_offline(&self) {
        self.int.lock().await.est.online = false;
    }

    /// Lê o estado real. Leituras de antes do último comando são descartadas.
    pub async fn atualizar(&self, rapido: bool) -> bool {
        let geracao = self.geracao.load(Ordering::SeqCst);
        let op = if rapido { Opcoes::RAPIDO } else { Opcoes::NORMAL };
        let Ok(r) = self.chamar(CMD_DP_QUERY, Map::new(), op).await else {
            self.marcar_offline().await;
            return false;
        };
        let Some(d) = r.get("dps").and_then(Value::as_object) else {
            self.marcar_offline().await;
            return false;
        };
        let mut i = self.int.lock().await;
        if geracao != self.geracao.load(Ordering::SeqCst) || Instant::now() < i.protegido_ate {
            return true;
        }
        let e = &mut i.est;
        e.ligada = d.get("20").and_then(Value::as_bool).unwrap_or(false);
        e.modo = if d.get("21").and_then(Value::as_str) == Some("colour") { "colour".into() } else { "white".into() };
        e.temperatura = ((num(d.get("23"), 500) as f64 / 10.0).round() as i64).clamp(0, 100) as u8;
        let mut v = 1000;
        if let Some(hsv) = d.get("24").and_then(Value::as_str).filter(|s| s.len() == 12) {
            if let (Ok(h), Ok(s), Ok(vv)) =
                (u16::from_str_radix(&hsv[0..4], 16), u16::from_str_radix(&hsv[4..8], 16), i64::from_str_radix(&hsv[8..12], 16))
            {
                e.matiz = h % 360;
                e.saturacao = s.min(1000);
                v = vv;
            }
        }
        let bruto = if e.modo == "colour" { v } else { num(d.get("22"), 500) };
        e.brilho = ((bruto as f64 / 10.0).round() as i64).clamp(1, 100) as u8;
        if let Some(t) = d.get("26") {
            e.timer = t.as_f64().unwrap_or(0.0) as u32;
            i.timer_lido = Instant::now();
        }
        true
    }

    /// Ajuste de brilho/temperatura/cor vindo do painel: muda na hora no estado e envia só o valor mais recente.
    pub async fn ajustar(self: &Arc<Self>, brilho: Option<u8>, temperatura: Option<u8>, cor: Option<(u16, u16)>) {
        let g = {
            let mut i = self.int.lock().await;
            if let Some(b) = brilho {
                i.est.brilho = b.clamp(1, 100);
            }
            if let Some(t) = temperatura {
                i.est.temperatura = t.min(100);
                i.est.modo = "white".into();
            }
            if let Some((h, s)) = cor {
                i.est.matiz = h % 360;
                i.est.saturacao = s.min(1000);
                i.est.modo = "colour".into();
            }
            if !i.est.ligada {
                return; // apagada não recebe ajuste
            }
            self.geracao.fetch_add(1, Ordering::SeqCst) + 1
        };
        let eu = Arc::clone(self);
        tokio::spawn(async move {
            // espera a vez; se nesse meio tempo chegou um ajuste mais novo, este não precisa sair
            tokio::time::sleep(Duration::from_millis(40)).await;
            for tentativa in 0..4u64 {
                if eu.geracao.load(Ordering::SeqCst) != g {
                    return;
                }
                let e = eu.int.lock().await.est.clone();
                let m = if e.modo == "colour" {
                    json!({ "21": "colour", "24": hsv_hex(e.matiz, e.saturacao, e.brilho) })
                } else {
                    white_dps(e.brilho, e.temperatura)
                };
                if eu.chamar(CMD_CONTROL, dps(m), Opcoes::RAPIDO).await.is_ok() {
                    eu.int.lock().await.protegido_ate = Instant::now() + Duration::from_millis(1500);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200 * (tentativa + 1))).await;
            }
            eu.marcar_offline().await;
        });
    }

    /// Liga. Sem predefinição: o que a última cena combinou (uma vez só); sem cena, volta como estava.
    pub async fn ligar(&self, preset: Option<(u8, u8)>) -> bool {
        let preset = match preset {
            Some(p) => Some(p),
            None => self.int.lock().await.pendente.take(),
        };
        let mut m = preset.map(|(b, t)| white_dps(b, t)).unwrap_or_else(|| json!({}));
        m["20"] = json!(true);
        m["26"] = json!(0);
        self.geracao.fetch_add(1, Ordering::SeqCst);
        if self.chamar(CMD_CONTROL, dps(m.clone()), Opcoes::NORMAL).await.is_err() {
            // Wi-Fi dormindo (apagada há muito tempo): acorda pelo Bluetooth e acerta o resto pelo Wi-Fi depois
            let cfg = self.cfg.read().await.clone();
            if crate::tuya::ble::ler_mac(&cfg.ble_mac).is_none() {
                return false;
            }
            if let Err(e) = crate::tuya::ble::ligar(&cfg.ble_mac, &cfg.local_key).await {
                self.int.lock().await.est.erro = Some(format!("Bluetooth: {e}"));
                return false;
            }
            tokio::time::sleep(Duration::from_millis(2500)).await;
            let _ = self.chamar(CMD_CONTROL, dps(m), Opcoes::NORMAL).await;
        }
        {
            let mut i = self.int.lock().await;
            i.est.ligada = true;
            i.est.online = true;
            i.est.timer = 0;
            if let Some((b, t)) = preset {
                i.est.brilho = b;
                i.est.temperatura = t;
                i.est.modo = "white".into();
            }
            i.protegido_ate = Instant::now() + Duration::from_millis(1500);
        }
        if preset.is_none() {
            tokio::time::sleep(Duration::from_millis(1600)).await;
            self.atualizar(true).await;
        }
        true
    }

    pub async fn desligar(&self) -> bool {
        // zera o timer junto: um timer ativo religaria a lâmpada quando terminasse
        self.geracao.fetch_add(1, Ordering::SeqCst);
        if self.chamar(CMD_CONTROL, dps(json!({ "20": false, "26": 0 })), Opcoes::NORMAL).await.is_err() {
            return false;
        }
        let mut i = self.int.lock().await;
        i.est.ligada = false;
        i.est.timer = 0;
        i.protegido_ate = Instant::now() + Duration::from_millis(1500);
        true
    }

    pub async fn alternar(&self) {
        self.int.lock().await.est.ocupada = true;
        let (online, ligada, tem_ble) = {
            let e = self.estado().await;
            (e.online, e.ligada, e.tem_ble)
        };
        if !online && !self.atualizar(true).await {
            // sem Wi-Fi: com Bluetooth configurado, ela provavelmente está apagada e dormindo, então liga
            if tem_ble {
                self.ligar(None).await;
            }
        } else if self.estado().await.ligada || (!online && ligada) {
            self.desligar().await;
        } else {
            self.ligar(None).await;
        }
        self.int.lock().await.est.ocupada = false;
    }

    /// Desliga daqui a `minutos` (0 cancela). Só com ela ligada.
    pub async fn timer(&self, minutos: u32) {
        if !self.estado().await.ligada {
            return;
        }
        let s = minutos * 60;
        if self.chamar(CMD_CONTROL, dps(json!({ "26": s })), Opcoes::NORMAL).await.is_ok() {
            let mut i = self.int.lock().await;
            i.est.timer = s;
            i.timer_lido = Instant::now();
        }
    }

    /// Cena: aplica na hora se estiver ligada; se apagada, fica combinado para o próximo "ligar".
    pub async fn cena(self: &Arc<Self>, b: u8, t: u8) {
        let ligada = self.estado().await.ligada;
        if ligada {
            self.ajustar(Some(b), Some(t), None).await;
        } else {
            self.int.lock().await.pendente = Some((b, t));
        }
    }

    /// Só a dona desta chave responde com o estado dela: é assim que se reconhece quem é quem num IP.
    pub async fn responde_em(&self, ip: &str, versao: f64) -> bool {
        let cfg = self.cfg.read().await.clone();
        matches!(
            proto::chamar(ip, &cfg.id, &cfg.local_key, versao, CMD_DP_QUERY, Map::new(), Opcoes::SONDA).await,
            Ok(v) if v.get("dps").is_some()
        )
    }

    pub async fn definir_nesta_rede(&self, sim: bool) {
        self.int.lock().await.est.nesta_rede = sim;
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn hsv_no_formato_da_tuya() {
        assert_eq!(hsv_hex(0, 1000, 100), "000003e803e8");
        assert_eq!(hsv_hex(359, 0, 1), "01670000000a");
        assert_eq!(hsv_hex(360, 2000, 50), "000003e801f4");
    }

    #[test]
    fn white_respeita_limites() {
        assert_eq!(white_dps(0, 200), json!({ "21": "white", "22": 10, "23": 1000 }));
        assert_eq!(white_dps(55, 30), json!({ "21": "white", "22": 550, "23": 300 }));
    }
}
