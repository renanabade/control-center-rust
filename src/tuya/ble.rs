//! Bluetooth (BLE) para acordar a lâmpada quando o Wi-Fi dela dorme depois de muito tempo apagada.
//!
//! Protocolo Tuya BLE: pede DEVICE_INFO (cifrado com md5 dos 6 primeiros caracteres da local_key), deriva a chave
//! de sessão do "srand" da resposta e manda o DP 20 = ligado.

use std::time::Duration;

use aes::Aes128;
use anyhow::{anyhow, bail, Context, Result};
use bluer::gatt::remote::Characteristic;
use bluer::{Address, AdapterEvent, DeviceEvent, DeviceProperty};
use futures::{pin_mut, StreamExt};
use md5::{Digest, Md5};
use rand::RngCore;
use tokio::sync::Mutex;

const NOTIFY: bluer::Uuid = bluer::Uuid::from_u128(0x00002b10_0000_1000_8000_00805f9b34fb);
const WRITE: bluer::Uuid = bluer::Uuid::from_u128(0x00002b11_0000_1000_8000_00805f9b34fb);
const FABRICANTE: u16 = 0x07D0;
const FUN_DEVICE_INFO: u16 = 0x0000;
const FUN_DPS: u16 = 0x0002;
const MTU: usize = 20;

/// O rádio faz uma conexão de cada vez: ligar várias dormindo é em fila.
static FILA: Mutex<()> = Mutex::const_new(());

pub fn ler_mac(mac: &str) -> Option<Address> {
    mac.trim().parse().ok()
}

/// Liga a lâmpada pelo Bluetooth. Leva alguns segundos.
pub async fn ligar(mac: &str, local_key: &str) -> Result<()> {
    let _vez = FILA.lock().await;
    let addr = ler_mac(mac).ok_or_else(|| anyhow!("MAC Bluetooth inválido ({mac})"))?;
    if local_key.len() < 6 {
        bail!("falta a chave local");
    }
    tokio::time::timeout(Duration::from_secs(20), ligar_agora(addr, local_key))
        .await
        .map_err(|_| anyhow!("a lâmpada não respondeu pelo Bluetooth"))?
}

async fn ligar_agora(addr: Address, local_key: &str) -> Result<()> {
    let sessao = bluer::Session::new().await.context("Bluetooth indisponível")?;
    let adaptador = sessao.default_adapter().await?;
    adaptador.set_powered(true).await.ok();

    // o anúncio acorda o rádio e diz a versão do protocolo (byte 6 dos dados do fabricante)
    let protocolo = procurar(&adaptador, addr, Duration::from_secs(6)).await.unwrap_or(3);

    let dev = adaptador.device(addr)?;
    if !dev.is_connected().await.unwrap_or(false) {
        dev.connect().await.context("não consegui conectar na lâmpada")?;
    }
    let resultado = conversar(&dev, local_key, protocolo).await;
    dev.disconnect().await.ok();
    resultado
}

async fn procurar(adaptador: &bluer::Adapter, addr: Address, tempo: Duration) -> Option<u8> {
    let eventos = adaptador.discover_devices().await.ok()?;
    pin_mut!(eventos);
    let fim = tokio::time::Instant::now() + tempo;
    // já pode estar no cache do BlueZ
    if let Some(p) = protocolo_de(adaptador, addr).await {
        return Some(p);
    }
    while let Ok(Some(ev)) = tokio::time::timeout_at(fim, eventos.next()).await {
        match ev {
            AdapterEvent::DeviceAdded(a) if a == addr => {
                if let Some(p) = protocolo_de(adaptador, addr).await {
                    return Some(p);
                }
                // espera os dados do fabricante chegarem
                let dev = adaptador.device(addr).ok()?;
                let mudancas = dev.events().await.ok()?;
                pin_mut!(mudancas);
                while let Ok(Some(DeviceEvent::PropertyChanged(prop))) = tokio::time::timeout_at(fim, mudancas.next()).await {
                    if let DeviceProperty::ManufacturerData(m) = prop {
                        if let Some(d) = m.get(&FABRICANTE) {
                            if d.len() > 6 {
                                return Some(d[6]);
                            }
                        }
                    }
                }
                return None;
            }
            _ => {}
        }
    }
    None
}

async fn protocolo_de(adaptador: &bluer::Adapter, addr: Address) -> Option<u8> {
    let m = adaptador.device(addr).ok()?.manufacturer_data().await.ok()??;
    m.get(&FABRICANTE).filter(|d| d.len() > 6).map(|d| d[6])
}

async fn caracteristicas(dev: &bluer::Device) -> Result<(Characteristic, Characteristic)> {
    let (mut wr, mut nt) = (None, None);
    for _ in 0..20 {
        if dev.is_services_resolved().await.unwrap_or(false) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    for svc in dev.services().await? {
        for c in svc.characteristics().await? {
            match c.uuid().await? {
                u if u == WRITE => wr = Some(c),
                u if u == NOTIFY => nt = Some(c),
                _ => {}
            }
        }
    }
    Ok((wr.ok_or_else(|| anyhow!("característica Tuya não encontrada"))?, nt.ok_or_else(|| anyhow!("característica Tuya não encontrada"))?))
}

async fn conversar(dev: &bluer::Device, local_key: &str, protocolo: u8) -> Result<()> {
    let (wr, nt) = caracteristicas(dev).await?;
    let prefixo = local_key.as_bytes()[..6].to_vec();
    let chave_login: [u8; 16] = Md5::digest(&prefixo).into();

    let notificacoes = nt.notify().await?;
    pin_mut!(notificacoes);

    enviar(&wr, FUN_DEVICE_INFO, &[], &chave_login, 4, protocolo).await?;
    let info = receber(&mut notificacoes, &chave_login, None).await?;
    if info.len() < 12 {
        bail!("resposta DEVICE_INFO curta");
    }
    let mut h = Md5::new();
    h.update(&prefixo);
    h.update(&info[6..12]);
    let chave_sessao: [u8; 16] = h.finalize().into();

    // DP 20 (liga/desliga), tipo bool, tamanho 1, valor 1
    enviar(&wr, FUN_DPS, &[20, 1, 1, 1], &chave_sessao, 5, protocolo).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    Ok(())
}

/// Remonta os fragmentos de uma notificação e decifra.
async fn receber<S>(notificacoes: &mut std::pin::Pin<&mut S>, chave_login: &[u8; 16], sessao: Option<&[u8; 16]>) -> Result<Vec<u8>>
where
    S: futures::Stream<Item = Vec<u8>>,
{
    let mut buf = Vec::new();
    let mut esperado: Option<usize> = None;
    loop {
        let pedaco = tokio::time::timeout(Duration::from_secs(5), notificacoes.next())
            .await
            .map_err(|_| anyhow!("a lâmpada não respondeu ao DEVICE_INFO"))?
            .ok_or_else(|| anyhow!("conexão Bluetooth fechada"))?;
        let mut pos = 0;
        let num = ler_varint(&pedaco, &mut pos);
        if num == 0 {
            buf.clear();
            esperado = Some(ler_varint(&pedaco, &mut pos));
            pos += 1; // versão do protocolo
        }
        buf.extend_from_slice(pedaco.get(pos..).unwrap_or_default());
        if let Some(n) = esperado {
            if buf.len() >= n {
                break;
            }
        }
    }
    if buf.len() < 17 {
        bail!("mensagem Bluetooth curta");
    }
    let chave = if buf[0] == 4 { chave_login } else { sessao.unwrap_or(chave_login) };
    let raw = cbc_decifrar(&buf[17..], chave, buf[1..17].try_into()?)?;
    if raw.len() < 12 {
        bail!("mensagem Bluetooth curta");
    }
    let len = u16::from_be_bytes([raw[10], raw[11]]) as usize;
    Ok(raw.get(12..12 + len).unwrap_or_default().to_vec())
}

async fn enviar(wr: &Characteristic, codigo: u16, dados: &[u8], chave: &[u8; 16], flag: u8, protocolo: u8) -> Result<()> {
    let enc = montar(codigo, dados, chave, flag);
    for pkt in fragmentar(&enc, protocolo) {
        wr.write_ext(&pkt, &bluer::gatt::remote::CharacteristicWriteRequest {
            op_type: bluer::gatt::WriteOp::Command,
            ..Default::default()
        })
        .await?;
    }
    Ok(())
}

fn montar(codigo: u16, dados: &[u8], chave: &[u8; 16], flag: u8) -> Vec<u8> {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let mut raw = Vec::new();
    raw.extend_from_slice(&seq.to_be_bytes());
    raw.extend_from_slice(&[0; 4]);
    raw.extend_from_slice(&codigo.to_be_bytes());
    raw.extend_from_slice(&(dados.len() as u16).to_be_bytes());
    raw.extend_from_slice(dados);
    let crc = crc16(&raw);
    raw.extend_from_slice(&crc.to_be_bytes());
    while raw.len() % 16 != 0 {
        raw.push(0);
    }
    let mut iv = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut iv);
    let mut out = vec![flag];
    out.extend_from_slice(&iv);
    out.extend_from_slice(&cbc_cifrar(&raw, chave, &iv));
    out
}

fn fragmentar(enc: &[u8], protocolo: u8) -> Vec<Vec<u8>> {
    let mut pacotes = Vec::new();
    let (mut pos, mut num) = (0usize, 0usize);
    while pos < enc.len() {
        let mut pkt = Vec::new();
        escrever_varint(&mut pkt, num);
        if num == 0 {
            escrever_varint(&mut pkt, enc.len());
            pkt.push(protocolo << 4);
        }
        let n = (MTU - pkt.len()).min(enc.len() - pos);
        pkt.extend_from_slice(&enc[pos..pos + n]);
        pos += n;
        num += 1;
        pacotes.push(pkt);
    }
    pacotes
}

fn cbc_cifrar(dados: &[u8], chave: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    use cbc::cipher::{block_padding::NoPadding, BlockEncryptMut, KeyIvInit};
    cbc::Encryptor::<Aes128>::new(chave.into(), iv.into()).encrypt_padded_vec_mut::<NoPadding>(dados)
}

fn cbc_decifrar(dados: &[u8], chave: &[u8; 16], iv: &[u8; 16]) -> Result<Vec<u8>> {
    use cbc::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
    cbc::Decryptor::<Aes128>::new(chave.into(), iv.into())
        .decrypt_padded_vec_mut::<NoPadding>(dados)
        .map_err(|_| anyhow!("mensagem Bluetooth inválida"))
}

fn crc16(d: &[u8]) -> u16 {
    let mut crc: u32 = 0xFFFF;
    for &b in d {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc as u16
}

fn escrever_varint(o: &mut Vec<u8>, mut v: usize) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v > 0 {
            b |= 0x80;
        }
        o.push(b);
        if v == 0 {
            break;
        }
    }
}

fn ler_varint(d: &[u8], pos: &mut usize) -> usize {
    let (mut v, mut shift) = (0usize, 0);
    while *pos < d.len() {
        let b = d[*pos];
        *pos += 1;
        v |= ((b & 0x7F) as usize) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    v
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn varint_ida_e_volta() {
        for v in [0, 1, 127, 128, 300, 16384] {
            let mut o = Vec::new();
            escrever_varint(&mut o, v);
            let mut p = 0;
            assert_eq!(ler_varint(&o, &mut p), v);
        }
    }

    #[test]
    fn fragmentos_cabem_no_mtu_e_remontam() {
        let chave = [7u8; 16];
        let enc = montar(FUN_DPS, &[20, 1, 1, 1], &chave, 5);
        let pkts = fragmentar(&enc, 3);
        assert!(pkts.iter().all(|p| p.len() <= MTU));
        // remonta como a lâmpada faria
        let mut buf = Vec::new();
        for p in &pkts {
            let mut pos = 0;
            if ler_varint(p, &mut pos) == 0 {
                ler_varint(p, &mut pos);
                pos += 1;
            }
            buf.extend_from_slice(&p[pos..]);
        }
        assert_eq!(buf, enc);
        let raw = cbc_decifrar(&buf[17..], &chave, buf[1..17].try_into().unwrap()).unwrap();
        assert_eq!(u16::from_be_bytes([raw[8], raw[9]]), FUN_DPS);
        assert_eq!(&raw[12..16], &[20, 1, 1, 1]);
        let crc = crc16(&raw[..16]);
        assert_eq!(u16::from_be_bytes([raw[16], raw[17]]), crc);
    }

    #[test]
    fn crc16_modbus() {
        // vetor conhecido do CRC-16/MODBUS
        assert_eq!(crc16(b"123456789"), 0x4B37);
    }
}
