//! Avisos UDP das lâmpadas (portas 6666 e 6667): é assim que elas dizem o próprio IP e a versão do protocolo.

use std::sync::LazyLock;

use md5::{Digest, Md5};
use serde_json::Value;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use super::proto::{abrir_35, ecb_decifrar};

/// Chave pública e fixa da Tuya para os avisos.
static CHAVE_UDP: LazyLock<[u8; 16]> = LazyLock::new(|| Md5::digest(b"yGAdlopoPVldABfn").into());

#[derive(Debug, Clone, PartialEq)]
pub struct Aviso {
    pub id: String,
    pub ip: String,
    pub versao: f64,
}

/// Lê um aviso. `None` se não for de um aparelho Tuya que dê para entender.
pub fn ler_aviso(pkt: &[u8]) -> Option<Aviso> {
    if pkt.len() < 28 {
        return None;
    }
    let plain = if u32::from_be_bytes(pkt[0..4].try_into().ok()?) == 0x0000_6699 {
        abrir_35(&pkt[..18], &pkt[18..], &CHAVE_UDP)?.1
    } else {
        let corpo = &pkt[20..pkt.len() - 8];
        // na porta 6666, os modelos antigos mandam sem cifrar
        ecb_decifrar(corpo, &CHAVE_UDP).unwrap_or_else(|| corpo.to_vec())
    };
    let abre = plain.iter().position(|&b| b == b'{')?;
    let j: Value = serde_json::from_slice(&plain[abre..]).ok()?;
    let id = j.get("gwId")?.as_str()?.to_string();
    let ip = j.get("ip")?.as_str()?.to_string();
    if id.is_empty() || ip.is_empty() {
        return None;
    }
    let versao = match j.get("version") {
        Some(Value::String(s)) => s.parse().unwrap_or(0.0),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        _ => 0.0,
    };
    Some(Aviso { id, ip, versao })
}

/// Fica escutando as duas portas. Parado na recepção, não gasta CPU.
pub fn ouvir(tx: mpsc::UnboundedSender<Aviso>) {
    for porta in [6666u16, 6667] {
        let tx = tx.clone();
        tokio::spawn(async move {
            let sock = match abrir(porta) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("avisos das lâmpadas: porta {porta} indisponível ({e})");
                    return;
                }
            };
            let mut buf = vec![0u8; 2048];
            loop {
                let Ok((n, _)) = sock.recv_from(&mut buf).await else { continue };
                if let Some(a) = ler_aviso(&buf[..n]) {
                    if tx.send(a).is_err() {
                        return;
                    }
                }
            }
        });
    }
}

fn abrir(porta: u16) -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    // reuse: outro programa (ou outra instância) também pode estar ouvindo a mesma porta
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    s.bind(&std::net::SocketAddr::from(([0, 0, 0, 0], porta)).into())?;
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s.into())
}

#[cfg(test)]
mod testes {
    use super::*;
    use crate::tuya::proto::ecb_cifrar;

    #[test]
    fn le_aviso_33() {
        let json = br#"{"ip":"192.168.0.42","gwId":"bf123","active":2,"ability":0,"mode":0,"encrypt":true,"productKey":"x","version":"3.3"}"#;
        let cifrado = ecb_cifrar(json, &CHAVE_UDP);
        let mut pkt = vec![0, 0, 0x55, 0xAA, 0, 0, 0, 0, 0, 0, 0, 0x13];
        pkt.extend_from_slice(&((cifrado.len() + 12) as u32).to_be_bytes());
        pkt.extend_from_slice(&[0, 0, 0, 0]);
        pkt.extend_from_slice(&cifrado);
        pkt.extend_from_slice(&[0; 4]);
        pkt.extend_from_slice(&[0, 0, 0xAA, 0x55]);
        let a = ler_aviso(&pkt).unwrap();
        assert_eq!(a, Aviso { id: "bf123".into(), ip: "192.168.0.42".into(), versao: 3.3 });
    }

    #[test]
    fn le_aviso_35() {
        let json = br#"{"ip":"10.0.0.7","gwId":"bf999","version":"3.5"}"#;
        let pkt = crate::tuya::proto::quadro_35(0x13, json, &CHAVE_UDP);
        let a = ler_aviso(&pkt).unwrap();
        assert_eq!(a.ip, "10.0.0.7");
        assert_eq!(a.versao, 3.5);
    }

    #[test]
    fn ignora_lixo() {
        assert!(ler_aviso(&[0u8; 40]).is_none());
    }
}
