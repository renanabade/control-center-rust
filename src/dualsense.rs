//! Saída do DualSense escrita direto no controle (hidraw), como o app do Windows: barra de luz, LED do Mute sempre
//! apagado, LEDs de jogador só se pedidos e a vibração curta que confirma o atalho.
//!
//! O driver do Linux (hid-playstation) também escreve no controle (acende o Mute a cada aperto, o LED de jogador ao
//! conectar): por isso o relatório é reenviado a cada segundo e logo depois de cada aperto do Mute.

/// Relatório de saída. `vibrar`: `Some(true)` liga os motores (confirmação), `Some(false)` desliga, `None` não mexe
/// (a vibração do jogo continua com o driver). `soltar_barra`: na conexão, tira a barra do controle do firmware.
pub fn relatorio(bluetooth: bool, seq: u8, cor: (u8, u8, u8), nivel: f64, leds_jogador: bool, vibrar: Option<bool>, soltar_barra: bool) -> Vec<u8> {
    let mut c = [0u8; 47];
    if let Some(v) = vibrar {
        c[0] = 0x03; // vibração compatível (motores simples)
        let m = if v { 0x60 } else { 0 };
        c[2] = m; // motor direito (fraco)
        c[3] = m; // motor esquerdo (forte)
    }
    c[1] = 0x01 | 0x04 | 0x10; // vale o LED do Mute, a barra de luz e os LEDs de jogador
    c[8] = 0x00; // LED do Mute apagado: o botão é do atalho
    if soltar_barra {
        c[38] = 0x02;
        c[41] = 0x02;
    }
    c[42] = 0x00; // brilho dos LEDs de jogador: máximo
    c[43] = if leds_jogador { 0x04 } else { 0x00 }; // só o do meio, jogador 1
    let k = nivel.clamp(0.0, 1.0);
    c[44] = (cor.0 as f64 * k).round() as u8;
    c[45] = (cor.1 as f64 * k).round() as u8;
    c[46] = (cor.2 as f64 * k).round() as u8;

    if !bluetooth {
        let mut usb = vec![0u8; 48];
        usb[0] = 0x02;
        usb[1..].copy_from_slice(&c);
        return usb;
    }
    let mut bt = vec![0u8; 78];
    bt[0] = 0x31;
    bt[1] = seq << 4;
    bt[2] = 0x10;
    bt[3..50].copy_from_slice(&c);
    // CRC32 sobre 0xA2 (cabeçalho HID de saída) + o relatório sem os 4 bytes finais
    let mut h = crc32fast::Hasher::new();
    h.update(&[0xA2]);
    h.update(&bt[..74]);
    bt[74..].copy_from_slice(&h.finalize().to_le_bytes());
    bt
}

/// Nível da barra na troca de modo: apagada 1,5 s e acende "respirando" em 1,2 s. `t` = tempo desde a troca.
pub fn nivel_transicao(t: std::time::Duration) -> f64 {
    let escuro = 1.5;
    let acender = 1.2;
    let s = t.as_secs_f64();
    if s < escuro {
        0.0
    } else if s >= escuro + acender {
        1.0
    } else {
        let x = (s - escuro) / acender;
        (1.0 - (std::f64::consts::PI * x).cos()) / 2.0
    }
}

pub const TRANSICAO: std::time::Duration = std::time::Duration::from_millis(2700);

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn usb_igual_ao_do_windows() {
        let r = relatorio(false, 0, (255, 0, 0), 0.5, false, None, false);
        assert_eq!(r.len(), 48);
        assert_eq!(r[0], 0x02);
        assert_eq!(r[2], 0x15); // flags: Mute, barra, jogador
        assert_eq!(r[9], 0); // Mute apagado
        assert_eq!(r[44], 0); // LEDs de jogador desligados
        assert_eq!(&r[45..48], &[128, 0, 0]);
    }

    #[test]
    fn bluetooth_com_crc() {
        let r = relatorio(true, 3, (0, 80, 255), 1.0, true, Some(true), true);
        assert_eq!(r.len(), 78);
        assert_eq!((r[0], r[1], r[2]), (0x31, 0x30, 0x10));
        assert_eq!((r[3], r[5], r[6]), (0x03, 0x60, 0x60));
        assert_eq!(r[3 + 43], 0x04);
        let mut h = crc32fast::Hasher::new();
        h.update(&[0xA2]);
        h.update(&r[..74]);
        assert_eq!(&r[74..], &h.finalize().to_le_bytes());
    }

    #[test]
    fn respira_na_troca() {
        use std::time::Duration;
        assert_eq!(nivel_transicao(Duration::from_millis(500)), 0.0);
        assert!((nivel_transicao(Duration::from_millis(2100)) - 0.5).abs() < 0.01);
        assert_eq!(nivel_transicao(Duration::from_secs(5)), 1.0);
    }
}
