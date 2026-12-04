//! Agenda: aplica cenas em horários marcados. Nunca liga nem desliga lâmpadas (as cenas não fazem isso).

use std::sync::Arc;
use std::time::Duration;

use crate::daemon::Servico;

/// (dia da semana 0 = domingo, "HH:MM") de agora, no fuso local.
fn agora() -> (u8, String) {
    // `date` evita puxar uma biblioteca de fuso horário só para isso
    let out = std::process::Command::new("date").arg("+%w %H:%M").output().ok();
    let s = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let (d, h) = s.split_once(' ').unwrap_or(("0", ""));
    (d.parse().unwrap_or(0), h.to_string())
}

pub fn deve_rodar(item: &crate::config::ItemAgenda, dia: u8, hora: &str) -> bool {
    item.hora == hora && (item.dias.is_empty() || item.dias.contains(&dia))
}

pub fn iniciar(svc: Arc<Servico>) {
    tokio::spawn(async move {
        let mut ultimo_minuto = String::new();
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let (dia, hora) = agora();
            if hora == ultimo_minuto {
                continue;
            }
            ultimo_minuto = hora.clone();
            let agenda = svc.config.read().await.agenda.clone();
            if !agenda.ligada {
                continue;
            }
            for item in agenda.itens.iter().filter(|i| deve_rodar(i, dia, &hora)) {
                if let Err(e) = svc.aplicar_cena(&item.cena).await {
                    eprintln!("agenda {}: {e}", item.hora);
                }
            }
        }
    });
}

#[cfg(test)]
mod testes {
    use super::*;
    use crate::config::ItemAgenda;

    #[test]
    fn respeita_dia_e_hora() {
        let todo_dia = ItemAgenda { hora: "22:00".into(), cena: "Noite".into(), dias: vec![] };
        assert!(deve_rodar(&todo_dia, 3, "22:00"));
        assert!(!deve_rodar(&todo_dia, 3, "22:01"));
        let util = ItemAgenda { hora: "08:00".into(), cena: "Trabalho".into(), dias: vec![1, 2, 3, 4, 5] };
        assert!(deve_rodar(&util, 1, "08:00"));
        assert!(!deve_rodar(&util, 0, "08:00"));
    }
}
