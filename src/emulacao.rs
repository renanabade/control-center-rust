//! Emulação de controle: o controle de verdade fica "preso" (EVIOCGRAB, só o app lê) e um controle virtual
//! (uinput) aparece para os jogos como Xbox 360 ou DualShock 4, repassando botões, eixos e vibração.
//!
//! Serve para jogo que só entende um tipo de controle: um DualSense vira um Xbox 360, um Xbox vira um DS4.

use std::collections::HashMap;
use std::path::PathBuf;

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, Device, EventSummary, EventType, FFEffect, FFEffectCode,
    InputEvent, InputId, KeyCode, UInputCode, UinputAbsSetup,
};

/// O Mute do DualSense está segurado: o direcional é do atalho, não do jogo.
pub static ATALHO_SEGURADO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Controles criados por uinput (os desta emulação, os da Steam...) ficam direto em /sys/devices/virtual/input.
/// Os de verdade por Bluetooth também ficam em /sys/devices/virtual, mas dentro do uhid: esses valem.
pub fn virtual_(sys: &std::path::Path) -> bool {
    std::fs::canonicalize(sys).map(|p| p.starts_with("/sys/devices/virtual/input")).unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modo {
    Xbox360,
    Ds4,
}

impl Modo {
    pub fn de(s: &str) -> Option<Modo> {
        match s {
            "xbox360" => Some(Modo::Xbox360),
            "ds4" => Some(Modo::Ds4),
            _ => None,
        }
    }

    pub fn nome(self) -> &'static str {
        match self {
            Modo::Xbox360 => "Xbox 360",
            Modo::Ds4 => "DualShock 4",
        }
    }

    /// Emular o próprio tipo não muda nada: aí não emula.
    pub fn serve_para(self, tipo: crate::controles::Tipo) -> bool {
        use crate::controles::Tipo;
        !matches!((self, tipo), (Modo::Xbox360, Tipo::Xbox) | (Modo::Ds4, Tipo::DualShock4))
    }
}

/// Faixa de um eixo.
#[derive(Clone, Copy)]
struct Faixa(i32, i32);

fn escala(v: i32, de: Faixa, para: Faixa) -> i32 {
    let span = (de.1 - de.0).max(1) as i64;
    let r = para.0 as i64 + (v - de.0) as i64 * (para.1 - para.0) as i64 / span;
    r.clamp(para.0 as i64, para.1 as i64) as i32
}

const STICKS: [AbsoluteAxisCode; 4] =
    [AbsoluteAxisCode::ABS_X, AbsoluteAxisCode::ABS_Y, AbsoluteAxisCode::ABS_RX, AbsoluteAxisCode::ABS_RY];
const GATILHOS: [AbsoluteAxisCode; 2] = [AbsoluteAxisCode::ABS_Z, AbsoluteAxisCode::ABS_RZ];
const HATS: [AbsoluteAxisCode; 2] = [AbsoluteAxisCode::ABS_HAT0X, AbsoluteAxisCode::ABS_HAT0Y];

fn botoes(modo: Modo) -> Vec<KeyCode> {
    let mut v = vec![
        KeyCode::BTN_SOUTH,
        KeyCode::BTN_EAST,
        KeyCode::BTN_NORTH,
        KeyCode::BTN_WEST,
        KeyCode::BTN_TL,
        KeyCode::BTN_TR,
        KeyCode::BTN_SELECT,
        KeyCode::BTN_START,
        KeyCode::BTN_MODE,
        KeyCode::BTN_THUMBL,
        KeyCode::BTN_THUMBR,
    ];
    if modo == Modo::Ds4 {
        v.extend([KeyCode::BTN_TL2, KeyCode::BTN_TR2]);
    }
    v
}

/// Como o controle virtual se apresenta: (nome, vendor, product, versão, faixa dos sticks, faixa dos gatilhos).
fn identidade(modo: Modo) -> (&'static str, u16, u16, u16, Faixa, Faixa) {
    match modo {
        // como o driver xpad cria um controle Xbox 360 com fio
        Modo::Xbox360 => ("Microsoft X-Box 360 pad", 0x045e, 0x028e, 0x0110, Faixa(-32768, 32767), Faixa(0, 255)),
        // como o hid-playstation cria um DualShock 4 (segunda versão) com fio
        Modo::Ds4 => ("Sony Interactive Entertainment Wireless Controller", 0x054c, 0x09cc, 0x8111, Faixa(0, 255), Faixa(0, 255)),
    }
}

fn criar_virtual(modo: Modo) -> std::io::Result<VirtualDevice> {
    let (nome, v, p, ver, sticks, gat) = identidade(modo);
    let mut teclas = AttributeSet::<KeyCode>::new();
    for b in botoes(modo) {
        teclas.insert(b);
    }
    let mut ff = AttributeSet::<FFEffectCode>::new();
    ff.insert(FFEffectCode::FF_RUMBLE);
    let centro = (sticks.0 + sticks.1 + 1) / 2;
    let (fuzz, flat) = if sticks.1 > 255 { (16, 128) } else { (0, 0) };
    let mut b = VirtualDevice::builder()?
        .name(nome)
        .input_id(InputId::new(BusType::BUS_USB, v, p, ver))
        .with_keys(&teclas)?
        .with_ff(&ff)?
        .with_ff_effects_max(16);
    for e in STICKS {
        b = b.with_absolute_axis(&UinputAbsSetup::new(e, AbsInfo::new(centro, sticks.0, sticks.1, fuzz, flat, 0)))?;
    }
    for e in GATILHOS {
        b = b.with_absolute_axis(&UinputAbsSetup::new(e, AbsInfo::new(0, gat.0, gat.1, 0, 0, 0)))?;
    }
    for e in HATS {
        b = b.with_absolute_axis(&UinputAbsSetup::new(e, AbsInfo::new(0, -1, 1, 0, 0, 0)))?;
    }
    b.build()
}

/// Traduz um evento do controle de verdade para o virtual.
struct Tradutor {
    modo: Modo,
    /// o controle de verdade usa o código antigo do xpad (BTN_X = 0x133 é o botão da esquerda);
    /// os da Sony usam o novo (BTN_NORTH = 0x133 é o de cima)
    origem_xpad: bool,
    faixas: HashMap<u16, Faixa>,
    sticks: Faixa,
    gatilhos: Faixa,
}

impl Tradutor {
    fn traduzir(&self, ev: InputEvent) -> Vec<InputEvent> {
        match ev.destructure() {
            EventSummary::Key(_, k, v) => {
                let mut k = k;
                // botões de cima/esquerda: o Xbox 360 do xpad e os PlayStation numeram ao contrário
                let destino_xpad = self.modo == Modo::Xbox360;
                if self.origem_xpad != destino_xpad {
                    k = match k {
                        KeyCode::BTN_NORTH => KeyCode::BTN_WEST,
                        KeyCode::BTN_WEST => KeyCode::BTN_NORTH,
                        o => o,
                    };
                }
                // o Xbox 360 não tem L2/R2 digitais (só os gatilhos analógicos)
                if self.modo == Modo::Xbox360 && matches!(k, KeyCode::BTN_TL2 | KeyCode::BTN_TR2) {
                    return vec![];
                }
                if !botoes(self.modo).contains(&k) {
                    return vec![];
                }
                vec![InputEvent::new(EventType::KEY.0, k.0, v)]
            }
            EventSummary::AbsoluteAxis(_, e, v) => {
                let de = self.faixas.get(&e.0).copied().unwrap_or(Faixa(0, 255));
                if STICKS.contains(&e) {
                    vec![InputEvent::new(EventType::ABSOLUTE.0, e.0, escala(v, de, self.sticks))]
                } else if GATILHOS.contains(&e) {
                    let g = escala(v, de, self.gatilhos);
                    let mut out = vec![InputEvent::new(EventType::ABSOLUTE.0, e.0, g)];
                    // o DS4 também avisa L2/R2 como botão; vindo do Xbox, isso precisa ser criado
                    if self.modo == Modo::Ds4 && self.origem_xpad {
                        let b = if e == AbsoluteAxisCode::ABS_Z { KeyCode::BTN_TL2 } else { KeyCode::BTN_TR2 };
                        out.push(InputEvent::new(EventType::KEY.0, b.0, (g > 30) as i32));
                    }
                    out
                } else if HATS.contains(&e) {
                    let v = if ATALHO_SEGURADO.load(std::sync::atomic::Ordering::Relaxed) { 0 } else { v.signum() };
                    vec![InputEvent::new(EventType::ABSOLUTE.0, e.0, v)]
                } else {
                    vec![]
                }
            }
            _ => vec![],
        }
    }
}

/// Roda a emulação de um controle até ele desconectar ou a tarefa ser cancelada.
/// Soltar a tarefa (abort) desfaz tudo: o controle virtual some e o de verdade volta a ser dos jogos.
pub async fn emular(evento: PathBuf, touchpad: Option<PathBuf>, tipo: crate::controles::Tipo, modo: Modo) -> std::io::Result<()> {
    let mut real = Device::open(&evento)?;
    let faixas: HashMap<u16, Faixa> =
        real.get_absinfo()?.map(|(c, i)| (c.0, Faixa(i.minimum(), i.maximum()))).collect();
    let (_, _, _, _, sticks, gatilhos) = identidade(modo);
    let trad = Tradutor { modo, origem_xpad: tipo == crate::controles::Tipo::Xbox, faixas, sticks, gatilhos };
    let virt = criar_virtual(modo)?;
    real.grab()?;
    let mut real = real.into_event_stream()?;
    // o touchpad também fica preso (senão vira mouse no desktop); o clique dele vira Back no Xbox 360, como no DSX
    let mut touch = match touchpad.map(Device::open) {
        Some(Ok(mut t)) => {
            let _ = t.grab();
            t.into_event_stream().ok()
        }
        _ => None,
    };
    let mut virt = virt.into_event_stream()?;
    // vibração: efeito do controle virtual → efeito enviado ao de verdade
    let mut efeitos: HashMap<i16, FFEffect> = HashMap::new();
    // os eventos chegam em lotes fechados por SYN_REPORT; o lote traduzido sai inteiro de uma vez
    let mut lote: Vec<InputEvent> = Vec::new();
    loop {
        tokio::select! {
            ev = real.next_event() => {
                let ev = ev?;
                if ev.event_type() == EventType::SYNCHRONIZATION {
                    if !lote.is_empty() {
                        virt.device_mut().emit(&lote)?;
                        lote.clear();
                    }
                } else {
                    lote.extend(trad.traduzir(ev));
                }
            }
            ev = async { touch.as_mut().unwrap().next_event().await }, if touch.is_some() => {
                match ev {
                    Ok(ev) => {
                        if let EventSummary::Key(_, KeyCode::BTN_LEFT, v) = ev.destructure() {
                            if modo == Modo::Xbox360 {
                                virt.device_mut().emit(&[InputEvent::new(EventType::KEY.0, KeyCode::BTN_SELECT.0, v)])?;
                            }
                        }
                    }
                    Err(_) => touch = None,
                }
            }
            ev = virt.next_event() => {
                let ev = ev?;
                match ev.destructure() {
                    EventSummary::UInput(u, UInputCode::UI_FF_UPLOAD, _) => {
                        let mut up = virt.device_mut().process_ff_upload(u)?;
                        let id = up.effect_id();
                        let dados = up.effect();
                        let r = match efeitos.get_mut(&id) {
                            Some(e) => e.update(dados),
                            None => real.device_mut().upload_ff_effect(dados).map(|e| {
                                efeitos.insert(id, e);
                            }),
                        };
                        up.set_retval(if r.is_ok() { 0 } else { -5 }); // -EIO
                    }
                    EventSummary::UInput(u, UInputCode::UI_FF_ERASE, _) => {
                        let er = virt.device_mut().process_ff_erase(u)?;
                        efeitos.remove(&(er.effect_id() as i16));
                    }
                    EventSummary::ForceFeedback(_, FFEffectCode::FF_GAIN, v) => {
                        let _ = real.device_mut().set_ff_gain(v.clamp(0, 0xffff) as u16);
                    }
                    EventSummary::ForceFeedback(_, c, v) => {
                        if let Some(e) = efeitos.get_mut(&(c.0 as i16)) {
                            let _ = if v > 0 { e.play(v) } else { e.stop() };
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn escala_os_eixos() {
        // DualSense (0-255) → Xbox (-32768..32767)
        assert_eq!(escala(0, Faixa(0, 255), Faixa(-32768, 32767)), -32768);
        assert_eq!(escala(255, Faixa(0, 255), Faixa(-32768, 32767)), 32767);
        assert!(escala(128, Faixa(0, 255), Faixa(-32768, 32767)).abs() < 200);
        // gatilho do Xbox One (0-1023) → DS4 (0-255)
        assert_eq!(escala(1023, Faixa(0, 1023), Faixa(0, 255)), 255);
    }

    #[test]
    fn troca_os_botoes_de_cima_e_da_esquerda() {
        let t = Tradutor { modo: Modo::Xbox360, origem_xpad: false, faixas: HashMap::new(), sticks: Faixa(-32768, 32767), gatilhos: Faixa(0, 255) };
        // triângulo (em cima) vira o Y do Xbox, que no xpad é o código 0x134
        let ev = InputEvent::new(EventType::KEY.0, KeyCode::BTN_NORTH.0, 1);
        assert_eq!(t.traduzir(ev)[0].code(), 0x134);
        // L2 digital some no Xbox 360
        assert!(t.traduzir(InputEvent::new(EventType::KEY.0, KeyCode::BTN_TL2.0, 1)).is_empty());
    }

    #[test]
    fn nao_emula_o_proprio_tipo() {
        use crate::controles::Tipo;
        assert!(!Modo::Xbox360.serve_para(Tipo::Xbox));
        assert!(Modo::Xbox360.serve_para(Tipo::DualSense));
        assert!(!Modo::Ds4.serve_para(Tipo::DualShock4));
    }
}

#[cfg(test)]
mod testes_reais {
    use super::*;

    /// Precisa de acesso ao /dev/uinput: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn cria_os_controles_virtuais() {
        for modo in [Modo::Xbox360, Modo::Ds4] {
            let mut v = criar_virtual(modo).expect("uinput");
            let sys = v.get_syspath().unwrap();
            let nome = std::fs::read_to_string(sys.join("name")).unwrap();
            assert_eq!(nome.trim(), identidade(modo).0);
            assert!(virtual_(&sys));
            // o próprio app não enxerga o virtual como um controle
            assert!(crate::controles::detectar().is_empty() || crate::controles::detectar().iter().all(|c| !sys.ends_with(&c.id)));
            eprintln!("{modo:?}: {} em {}", nome.trim(), sys.display());
        }
    }
}

