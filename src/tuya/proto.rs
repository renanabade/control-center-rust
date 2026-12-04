//! Protocolo local Tuya (TCP 6668).
//!
//! - 3.3: quadros `0x55AA`, AES-128-ECB com a `local_key`, CRC32.
//! - 3.5: quadros `0x6699`, AES-GCM com uma chave combinada a cada conexão.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use aes::Aes128;
use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce, Tag};
use anyhow::{anyhow, bail, Result};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde_json::{json, Map, Value};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

pub const PORTA: u16 = 6668;
pub const CMD_CONTROL: u32 = 0x07;
pub const CMD_DP_QUERY: u32 = 0x0A;

const PREFIXO_33: u32 = 0x0000_55AA;
const SUFIXO_33: u32 = 0x0000_AA55;
const PREFIXO_35: u32 = 0x0000_6699;
const SUFIXO_35: u32 = 0x0000_9966;
const CMD_NEG_INICIO: u32 = 0x03;
const CMD_NEG_RESPOSTA: u32 = 0x04;
const CMD_NEG_FIM: u32 = 0x05;
const CMD_CONTROL_NOVO: u32 = 0x0D;
const CMD_QUERY_NOVO: u32 = 0x10;

static SEQ: AtomicU32 = AtomicU32::new(0);

fn seq() -> u32 {
    SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

/// Falha ao falar com a lâmpada. O código segue o estilo do tinytuya, para as dicas serem as mesmas.
#[derive(Debug, Clone)]
pub struct Falha {
    pub codigo: &'static str,
    pub mensagem: String,
}

impl Falha {
    fn new(codigo: &'static str, mensagem: impl Into<String>) -> Self {
        Self { codigo, mensagem: mensagem.into() }
    }

    /// O que provavelmente está errado, em português.
    pub fn dica(&self) -> &'static str {
        match self.codigo {
            "901" | "905" => "sem conexão: VPN bloqueando a rede local, IP errado ou lâmpada sem energia",
            "902" => "a lâmpada não respondeu a tempo",
            "914" => "chave local ou versão errada (lâmpada readicionada no app?)",
            "key" => "falta a chave local: entre com a conta Smart Life",
            _ => "",
        }
    }
}

impl std::fmt::Display for Falha {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Err {}: {}", self.codigo, self.mensagem)?;
        let d = self.dica();
        if !d.is_empty() {
            write!(f, " ({d})")?;
        }
        Ok(())
    }
}

/// Opções de uma conversa.
#[derive(Clone, Copy)]
pub struct Opcoes {
    pub tempo: Duration,
    pub tentativas: u32,
}

impl Opcoes {
    pub const NORMAL: Opcoes = Opcoes { tempo: Duration::from_millis(3000), tentativas: 2 };
    pub const RAPIDO: Opcoes = Opcoes { tempo: Duration::from_millis(2000), tentativas: 0 };
    pub const SONDA: Opcoes = Opcoes { tempo: Duration::from_millis(1500), tentativas: 0 };
}

// ---------------------------------------------------------------- cripto

fn chave16(key: &str) -> Option<[u8; 16]> {
    key.as_bytes().try_into().ok()
}

pub(crate) fn ecb_cifrar(plain: &[u8], key: &[u8; 16]) -> Vec<u8> {
    use ecb::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyInit};
    ecb::Encryptor::<Aes128>::new(key.into()).encrypt_padded_vec_mut::<Pkcs7>(plain)
}

pub(crate) fn ecb_decifrar(cipher: &[u8], key: &[u8; 16]) -> Option<Vec<u8>> {
    use ecb::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyInit};
    ecb::Decryptor::<Aes128>::new(key.into()).decrypt_padded_vec_mut::<Pkcs7>(cipher).ok()
}

fn hmac256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac aceita qualquer tamanho");
    m.update(data);
    m.finalize().into_bytes().into()
}

fn agora() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---------------------------------------------------------------- 3.3

fn empacotar_33(cmd: u32, payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(24 + payload.len());
    buf.extend_from_slice(&PREFIXO_33.to_be_bytes());
    buf.extend_from_slice(&seq().to_be_bytes());
    buf.extend_from_slice(&cmd.to_be_bytes());
    buf.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
    buf.extend_from_slice(payload);
    let crc = crc32fast::hash(&buf);
    buf.extend_from_slice(&crc.to_be_bytes());
    buf.extend_from_slice(&SUFIXO_33.to_be_bytes());
    buf
}

async fn ler_exato(s: &mut TcpStream, n: usize, tempo: Duration) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    timeout(tempo, s.read_exact(&mut buf)).await.map_err(|_| anyhow!("tempo esgotado"))??;
    Ok(buf)
}

async fn conectar(ip: &str, porta: u16, tempo: Duration) -> Result<TcpStream> {
    let s = timeout(tempo, TcpStream::connect((ip, porta))).await.map_err(|_| anyhow!("conexao"))??;
    s.set_nodelay(true).ok();
    Ok(s)
}

/// Uma conversa completa: monta o comando, envia e lê a resposta.
pub async fn chamar(
    ip: &str,
    dev_id: &str,
    key: &str,
    versao: f64,
    cmd: u32,
    extra: Map<String, Value>,
    op: Opcoes,
) -> Result<Value, Falha> {
    let Some(k) = chave16(key) else {
        return Err(Falha::new("key", "chave local ausente ou inválida"));
    };
    if (versao - 3.5).abs() < 0.01 {
        return chamar_35(ip, &k, cmd, extra, op).await;
    }
    if (versao - 3.3).abs() > 0.01 {
        return Err(Falha::new("ver", format!("versão {versao} do protocolo não suportada (só 3.3 e 3.5)")));
    }

    let mut corpo = Map::new();
    if cmd == CMD_DP_QUERY {
        corpo.insert("gwId".into(), dev_id.into());
    }
    corpo.insert("devId".into(), dev_id.into());
    corpo.insert("uid".into(), dev_id.into());
    corpo.insert("t".into(), agora().to_string().into());
    corpo.extend(extra);

    let cifrado = ecb_cifrar(Value::Object(corpo).to_string().as_bytes(), &k);
    let payload = if cmd == CMD_DP_QUERY {
        cifrado // consulta não leva o cabeçalho "3.3"
    } else {
        let mut p = b"3.3".to_vec();
        p.extend_from_slice(&[0u8; 12]);
        p.extend_from_slice(&cifrado);
        p
    };
    let pacote = empacotar_33(cmd, &payload);

    let mut ultima = Falha::new("905", "sem resposta");
    for _ in 0..=op.tentativas {
        match conversa_33(ip, &pacote, cmd, &k, op.tempo, PORTA).await {
            Ok(Ok(v)) => return Ok(v),
            Ok(Err(f)) => return Err(f), // a lâmpada respondeu com erro: insistir não muda nada
            Err(e) => {
                let txt = e.to_string();
                ultima = if txt == "conexao" {
                    Falha::new("905", "inacessível")
                } else {
                    Falha::new("902", txt)
                };
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(ultima)
}

async fn conversa_33(ip: &str, pacote: &[u8], cmd: u32, k: &[u8; 16], tempo: Duration, porta: u16) -> Result<Result<Value, Falha>> {
    let mut s = conectar(ip, porta, tempo).await?;
    timeout(tempo, s.write_all(pacote)).await.map_err(|_| anyhow!("tempo esgotado"))??;
    for _ in 0..6 {
        let cab = ler_exato(&mut s, 16, tempo).await?;
        let rcmd = u32::from_be_bytes(cab[8..12].try_into()?);
        let len = u32::from_be_bytes(cab[12..16].try_into()?) as usize;
        if !(8..=64 * 1024).contains(&len) {
            bail!("quadro com tamanho inválido");
        }
        let data = ler_exato(&mut s, len, tempo).await?;
        if rcmd != cmd {
            continue; // heartbeats e avisos
        }
        let mut inicio = 0;
        let mut retcode = 0u32;
        if len >= 12 && u32::from_be_bytes(data[0..4].try_into()?) & 0xFFFF_FF00 == 0 {
            retcode = u32::from_be_bytes(data[0..4].try_into()?);
            inicio = 4;
        }
        let mut pl = &data[inicio..len - 8];
        if retcode != 0 {
            return Ok(Err(Falha::new("904", format!("retorno {retcode} da lâmpada"))));
        }
        if pl.is_empty() {
            return Ok(Ok(json!({})));
        }
        if pl.len() > 15 && pl.starts_with(b"3.") {
            pl = &pl[15..];
        }
        let texto = match ecb_decifrar(pl, k) {
            Some(p) => String::from_utf8_lossy(&p).into_owned(),
            None => String::from_utf8_lossy(pl).into_owned(),
        };
        return Ok(match serde_json::from_str::<Value>(&texto) {
            Ok(Value::Object(o)) if o.contains_key("Error") || o.contains_key("Err") => Err(Falha::new(
                "914",
                o.get("Error").and_then(Value::as_str).unwrap_or(&texto).to_string(),
            )),
            Ok(v @ Value::Object(_)) => Ok(v),
            _ => Err(Falha::new("914", texto)),
        });
    }
    bail!("a lâmpada não respondeu a tempo")
}

// ---------------------------------------------------------------- 3.5

pub(crate) fn quadro_35(cmd: u32, plain: &[u8], key: &[u8; 16]) -> Vec<u8> {
    let mut iv = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut iv);
    quadro_35_com_iv(cmd, plain, key, iv, seq())
}

fn quadro_35_com_iv(cmd: u32, plain: &[u8], key: &[u8; 16], iv: [u8; 12], seq: u32) -> Vec<u8> {
    let mut buf = Vec::with_capacity(18 + 12 + plain.len() + 16 + 4);
    buf.extend_from_slice(&PREFIXO_35.to_be_bytes());
    buf.extend_from_slice(&[0, 0]);
    buf.extend_from_slice(&seq.to_be_bytes());
    buf.extend_from_slice(&cmd.to_be_bytes());
    buf.extend_from_slice(&((12 + plain.len() + 16) as u32).to_be_bytes());
    buf.extend_from_slice(&iv);
    let mut corpo = plain.to_vec();
    let aad = buf[4..18].to_vec();
    let tag = Aes128Gcm::new(key.into())
        .encrypt_in_place_detached(Nonce::from_slice(&iv), &aad, &mut corpo)
        .expect("GCM não falha ao cifrar");
    buf.extend_from_slice(&corpo);
    buf.extend_from_slice(&tag);
    buf.extend_from_slice(&SUFIXO_35.to_be_bytes());
    buf
}

/// Decifra um quadro 3.5 inteiro (cabeçalho de 18 bytes + corpo + sufixo).
pub(crate) fn abrir_35(cab: &[u8], corpo: &[u8], key: &[u8; 16]) -> Option<(u32, Vec<u8>)> {
    if cab.len() < 18 || u32::from_be_bytes(cab[0..4].try_into().ok()?) != PREFIXO_35 {
        return None;
    }
    let cmd = u32::from_be_bytes(cab[10..14].try_into().ok()?);
    let len = u32::from_be_bytes(cab[14..18].try_into().ok()?) as usize;
    if len < 28 || corpo.len() < len {
        return None;
    }
    let iv = &corpo[..12];
    let mut plain = corpo[12..len - 16].to_vec();
    let tag = Tag::from_slice(&corpo[len - 16..len]);
    Aes128Gcm::new(key.into())
        .decrypt_in_place_detached(Nonce::from_slice(iv), &cab[4..18], &mut plain, tag)
        .ok()?;
    Some((cmd, plain))
}

async fn ler_35(s: &mut TcpStream, key: &[u8; 16], tempo: Duration) -> Result<(u32, Vec<u8>)> {
    let cab = ler_exato(s, 18, tempo).await?;
    if u32::from_be_bytes(cab[0..4].try_into()?) != PREFIXO_35 {
        bail!("quadro fora do protocolo 3.5");
    }
    let len = u32::from_be_bytes(cab[14..18].try_into()?) as usize;
    if !(28..=64 * 1024).contains(&len) {
        bail!("quadro com tamanho inválido");
    }
    let corpo = ler_exato(s, len + 4, tempo).await?;
    abrir_35(&cab, &corpo, key).ok_or_else(|| anyhow!("chave recusada"))
}

/// Mistura os dois números da negociação na chave da sessão.
pub(crate) fn chave_sessao(meu: &[u8; 16], dela: &[u8; 16], key: &[u8; 16]) -> [u8; 16] {
    let mut mistura = [0u8; 16];
    for i in 0..16 {
        mistura[i] = meu[i] ^ dela[i];
    }
    Aes128Gcm::new(key.into())
        .encrypt_in_place_detached(Nonce::from_slice(&meu[..12]), &[], &mut mistura)
        .expect("GCM não falha ao cifrar");
    mistura
}

/// Combina a chave da conexão: um número de cada lado, cifrados com a local_key.
async fn negociar(s: &mut TcpStream, key: &[u8; 16], tempo: Duration) -> Result<Option<[u8; 16]>> {
    let mut aleatorio = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut aleatorio);
    let meu: [u8; 16] = hex::encode(aleatorio).as_bytes().try_into()?;
    timeout(tempo, s.write_all(&quadro_35(CMD_NEG_INICIO, &meu, key))).await??;

    let mut resposta = None;
    for _ in 0..4 {
        let (cmd, plain) = ler_35(s, key, tempo).await?;
        if cmd == CMD_NEG_RESPOSTA {
            resposta = Some(plain);
            break;
        }
    }
    let Some(r) = resposta else { return Ok(None) };
    let esperado = hmac256(key, &meu);
    // alguns firmwares põem um código de retorno de 4 bytes na frente
    let inicio = if r.len() >= 52 && r[20..52] == esperado { 4 } else { 0 };
    if r.len() < inicio + 48 || r[inicio + 16..inicio + 48] != esperado {
        return Ok(None);
    }
    let dela: [u8; 16] = r[inicio..inicio + 16].try_into()?;
    timeout(tempo, s.write_all(&quadro_35(CMD_NEG_FIM, &hmac256(key, &dela), key))).await??;
    Ok(Some(chave_sessao(&meu, &dela, key)))
}

async fn chamar_35(ip: &str, k: &[u8; 16], cmd: u32, extra: Map<String, Value>, op: Opcoes) -> Result<Value, Falha> {
    let cmd_real = if cmd == CMD_DP_QUERY { CMD_QUERY_NOVO } else { CMD_CONTROL_NOVO };
    let plain = if cmd == CMD_DP_QUERY {
        b"{}".to_vec()
    } else {
        // o controle novo embrulha os dps em "data" e leva o cabeçalho de versão
        let dados = extra.get("dps").cloned().map(|d| json!({ "dps": d })).unwrap_or(Value::Object(extra));
        let corpo = json!({ "protocol": 5, "t": agora(), "data": dados });
        let mut p = b"3.5".to_vec();
        p.extend_from_slice(&[0u8; 12]);
        p.extend_from_slice(corpo.to_string().as_bytes());
        p
    };

    let mut ultima = Falha::new("905", "sem resposta");
    for _ in 0..=op.tentativas {
        match conversa_35(ip, k, cmd_real, &plain, op.tempo, PORTA).await {
            Ok(r) => return r,
            Err(e) => {
                let txt = e.to_string();
                if txt == "chave recusada" {
                    return Err(Falha::new("914", "a lâmpada recusou a chave"));
                }
                ultima = if txt == "conexao" { Falha::new("905", "inacessível") } else { Falha::new("902", txt) };
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(ultima)
}

async fn conversa_35(ip: &str, k: &[u8; 16], cmd: u32, plain: &[u8], tempo: Duration, porta: u16) -> Result<Result<Value, Falha>> {
    let mut s = conectar(ip, porta, tempo).await?;
    let Some(sessao) = negociar(&mut s, k, tempo).await? else {
        return Ok(Err(Falha::new("914", "a lâmpada recusou a chave")));
    };
    timeout(tempo, s.write_all(&quadro_35(cmd, plain, &sessao))).await??;
    for _ in 0..6 {
        let (rcmd, pl) = ler_35(&mut s, &sessao, tempo).await?;
        if rcmd != cmd {
            continue;
        }
        if pl.len() >= 4 {
            let rc = u32::from_be_bytes(pl[0..4].try_into()?);
            if rc > 0 && rc < 256 {
                return Ok(Err(Falha::new("904", format!("retorno {rc} da lâmpada"))));
            }
        }
        let Some(abre) = pl.iter().position(|&b| b == b'{') else {
            return Ok(Ok(json!({})));
        };
        let mut obj: Value = match serde_json::from_slice(&pl[abre..]) {
            Ok(v @ Value::Object(_)) => v,
            _ => return Ok(Err(Falha::new("914", "resposta inválida"))),
        };
        // o 3.5 pode embrulhar em "data": deixa no mesmo formato do 3.3
        if let Some(dps) = obj.get("data").and_then(|d| d.get("dps")).cloned() {
            obj["dps"] = dps;
        }
        return Ok(Ok(obj));
    }
    bail!("a lâmpada não respondeu a tempo")
}

/// Só conecta e fecha, sem enviar nada: diz se a porta das lâmpadas está aberta.
pub async fn porta_aberta(ip: &str) -> bool {
    conectar(ip, PORTA, Duration::from_millis(600)).await.is_ok()
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn ecb_ida_e_volta() {
        let k = *b"0123456789abcdef";
        let c = ecb_cifrar(b"{\"dps\":{\"20\":true}}", &k);
        assert_eq!(c.len() % 16, 0);
        assert_eq!(ecb_decifrar(&c, &k).unwrap(), b"{\"dps\":{\"20\":true}}");
    }

    #[test]
    fn quadro_33_tem_crc_e_sufixo() {
        let p = empacotar_33(CMD_CONTROL, b"abc");
        assert_eq!(&p[0..4], &PREFIXO_33.to_be_bytes());
        assert_eq!(u32::from_be_bytes(p[12..16].try_into().unwrap()), 3 + 8);
        let crc = crc32fast::hash(&p[..19]);
        assert_eq!(&p[19..23], &crc.to_be_bytes());
        assert_eq!(&p[23..27], &SUFIXO_33.to_be_bytes());
    }

    #[test]
    fn quadro_35_ida_e_volta() {
        let k = *b"0123456789abcdef";
        let q = quadro_35(CMD_CONTROL_NOVO, b"3.5 teste", &k);
        let (cmd, plain) = abrir_35(&q[..18], &q[18..], &k).unwrap();
        assert_eq!(cmd, CMD_CONTROL_NOVO);
        assert_eq!(plain, b"3.5 teste");
        // chave errada não abre
        assert!(abrir_35(&q[..18], &q[18..], b"fedcba9876543210").is_none());
    }

    /// Uma lâmpada 3.5 de mentira, para testar a negociação e o comando de ponta a ponta.
    #[tokio::test]
    async fn conversa_35_com_lampada_falsa() {
        use tokio::net::TcpListener;
        let k = *b"0123456789abcdef";
        let lis = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let porta = lis.local_addr().unwrap().port();
        let lampada = tokio::spawn(async move {
            let (mut s, _) = lis.accept().await.unwrap();
            let t = Duration::from_secs(2);
            let (cmd, meu) = ler_35(&mut s, &k, t).await.unwrap();
            assert_eq!(cmd, CMD_NEG_INICIO);
            let dela = *b"fedcba9876543210";
            let mut resp = dela.to_vec();
            resp.extend_from_slice(&hmac256(&k, &meu));
            s.write_all(&quadro_35(CMD_NEG_RESPOSTA, &resp, &k)).await.unwrap();
            let (cmd, fim) = ler_35(&mut s, &k, t).await.unwrap();
            assert_eq!(cmd, CMD_NEG_FIM);
            assert_eq!(fim, hmac256(&k, &dela));
            let sessao = chave_sessao(&meu.try_into().unwrap(), &dela, &k);
            let (cmd, pedido) = ler_35(&mut s, &sessao, t).await.unwrap();
            assert_eq!(cmd, CMD_QUERY_NOVO);
            assert_eq!(pedido, b"{}");
            let mut r = vec![0u8; 4];
            r.extend_from_slice(br#"{"protocol":4,"data":{"dps":{"20":true,"22":500}}}"#);
            s.write_all(&quadro_35(CMD_QUERY_NOVO, &r, &sessao)).await.unwrap();
        });
        let v = conversa_35("127.0.0.1", &k, CMD_QUERY_NOVO, b"{}", Duration::from_secs(2), porta).await;
        lampada.await.unwrap();
        let v = v.unwrap().unwrap();
        assert_eq!(v["dps"]["20"], json!(true));
        assert_eq!(v["dps"]["22"], json!(500));
    }
}
