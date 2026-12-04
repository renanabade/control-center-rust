//! Login por QR no app Smart Life e busca das lâmpadas da conta (id, nome, chave local, dps).
//!
//! É o mesmo caminho da integração oficial da Tuya para o Home Assistant (tuya-device-sharing-sdk):
//! o QR é escaneado no celular, e as respostas vêm cifradas com AES-GCM por requisição.
//! O login não fica salvo: serve só para buscar as chaves uma vez.

use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;

const CLIENT_ID: &str = "HA_3y9q4ak7g4ephrvke";
const SCHEMA: &str = "haauthorize";
const LOGIN_URL: &str = "https://apigw.iotbing.com";

/// Categorias de iluminação da Tuya: lâmpada, fita de LED, teto, abajur e dimmer.
const CATEGORIAS_LUZ: &[&str] = &["dj", "dd", "dc", "xdd", "fwd", "fsd", "tyndj", "tgq", "tgkg", "sxd", "ykq"];

/// Uma lâmpada da conta, com o que é preciso para falar com ela pela rede local.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LampadaDaConta {
    pub id: String,
    pub nome: String,
    pub local_key: String,
    pub categoria: String,
    /// número do dp → código (20 → switch_led...). Nem todo modelo usa os mesmos números.
    pub dps: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct Sessao {
    endpoint: String,
    access_token: String,
    refresh_token: String,
    user_code: String,
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("control-center")
        .build()
        .expect("cliente http")
}

/// Passo 1: pede o QR. Devolve o token (vai dentro do QR) e o texto a ser codificado.
pub async fn pedir_qr(user_code: &str) -> Result<(String, String)> {
    let url = format!("{LOGIN_URL}/v1.0/m/life/home-assistant/qrcode/tokens?clientid={CLIENT_ID}&usercode={user_code}&schema={SCHEMA}");
    let r: Value = http().post(url).send().await?.json().await?;
    if r["success"] != Value::Bool(true) {
        bail!("o Smart Life recusou o User Code: {}", r["msg"].as_str().unwrap_or("erro desconhecido"));
    }
    let token = r["result"]["qrcode"].as_str().ok_or_else(|| anyhow!("resposta sem QR"))?.to_string();
    let texto = format!("tuyaSmart--qrLogin?token={token}");
    Ok((token, texto))
}

/// Passo 2: espera o QR ser escaneado e confirmado no celular (até `limite`).
pub async fn esperar_login(token: &str, user_code: &str, limite: Duration) -> Result<Sessao> {
    let url = format!("{LOGIN_URL}/v1.0/m/life/home-assistant/qrcode/tokens/{token}?clientid={CLIENT_ID}&usercode={user_code}");
    let fim = tokio::time::Instant::now() + limite;
    while tokio::time::Instant::now() < fim {
        if let Ok(resp) = http().get(&url).send().await {
            if let Ok(r) = resp.json::<Value>().await {
                if r["success"] == Value::Bool(true) {
                    let res = &r["result"];
                    let s = |k: &str| res[k].as_str().unwrap_or_default().to_string();
                    return Ok(Sessao {
                        endpoint: s("endpoint"),
                        access_token: s("access_token"),
                        refresh_token: s("refresh_token"),
                        user_code: user_code.to_string(),
                    });
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    bail!("tempo esgotado esperando a confirmação no celular")
}

// ---------------------------------------------------------------- requisições cifradas

fn hex_md5(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}

fn hmac_hex(key: &[u8], data: &[u8]) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac");
    m.update(data);
    hex::encode(m.finalize().into_bytes())
}

fn nonce_aleatorio() -> String {
    const T: &[u8] = b"ABCDEFGHJKMNPQRSTWXYZabcdefhijkmnprstwxyz2345678";
    let mut r = rand::thread_rng();
    (0..12).map(|_| T[r.gen_range(0..T.len())] as char).collect()
}

fn cifrar(texto: &str, segredo: &str) -> String {
    let nonce = nonce_aleatorio();
    let c = Aes128Gcm::new_from_slice(segredo.as_bytes()).expect("segredo de 16");
    let cifrado = c.encrypt(Nonce::from_slice(nonce.as_bytes()), texto.as_bytes()).expect("gcm");
    format!("{}{}", B64.encode(nonce.as_bytes()), B64.encode(cifrado))
}

fn decifrar(dados: &str, segredo: &str) -> Result<String> {
    let bruto = B64.decode(dados)?;
    if bruto.len() < 12 {
        bail!("resposta cifrada curta");
    }
    let c = Aes128Gcm::new_from_slice(segredo.as_bytes()).expect("segredo de 16");
    let plain = c
        .decrypt(Nonce::from_slice(&bruto[..12]), &bruto[12..])
        .map_err(|_| anyhow!("não consegui decifrar a resposta da Tuya"))?;
    Ok(String::from_utf8(plain)?)
}

impl Sessao {
    async fn get(&self, caminho: &str, params: Option<Value>) -> Result<Value> {
        let rid = uuid::Uuid::new_v4().to_string();
        let hash_key = hex_md5(&format!("{rid}{}", self.refresh_token));
        // o segredo da requisição: HMAC-SHA256(rid, hash_key), 16 primeiros caracteres em hexa
        let segredo = hmac_hex(rid.as_bytes(), hash_key.as_bytes())[..16].to_string();

        let mut query_enc = String::new();
        let mut url = format!("{}{caminho}", self.endpoint);
        if let Some(p) = params {
            query_enc = cifrar(&p.to_string(), &segredo);
            url = format!("{url}?encdata={}", urlencode(&query_enc));
        }
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis().to_string();
        let mut assinatura = format!("X-appKey={CLIENT_ID}||X-requestId={rid}||X-time={t}");
        if !self.access_token.is_empty() {
            assinatura.push_str(&format!("||X-token={}", self.access_token));
        }
        assinatura.push_str(&query_enc);
        let sign = hmac_hex(hash_key.as_bytes(), assinatura.as_bytes());

        let mut req = http()
            .get(url)
            .header("X-appKey", CLIENT_ID)
            .header("X-requestId", &rid)
            .header("X-sid", "")
            .header("X-time", &t)
            .header("X-sign", sign);
        if !self.access_token.is_empty() {
            req = req.header("X-token", &self.access_token);
        }
        let mut r: Value = req.send().await?.error_for_status()?.json().await?;
        if r["success"] != Value::Bool(true) {
            bail!("Tuya: {}", r["msg"].as_str().unwrap_or("erro desconhecido"));
        }
        if let Some(res) = r["result"].as_str() {
            let texto = decifrar(res, &segredo)?;
            r["result"] = serde_json::from_str(&texto).unwrap_or(Value::String(texto));
        }
        Ok(r)
    }

    /// Todas as lâmpadas de todas as casas da conta.
    pub async fn lampadas(&self) -> Result<Vec<LampadaDaConta>> {
        let casas = self.get("/v1.0/m/life/users/homes", None).await.context("ler as casas da conta")?;
        let mut out = Vec::new();
        let mut categorias = std::collections::BTreeSet::new();
        for casa in casas["result"].as_array().cloned().unwrap_or_default() {
            let home_id = match &casa["ownerId"] {
                Value::String(s) => s.clone(),
                v => v.to_string(),
            };
            let devs = self
                .get("/v1.0/m/life/ha/home/devices", Some(serde_json::json!({ "homeId": home_id })))
                .await
                .context("ler os aparelhos")?;
            for d in devs["result"].as_array().cloned().unwrap_or_default() {
                let cat = d["category"].as_str().unwrap_or_default().to_string();
                categorias.insert(cat.clone());
                if !CATEGORIAS_LUZ.contains(&cat.as_str()) {
                    continue;
                }
                let id = d["id"].as_str().unwrap_or_default().to_string();
                let mut dps = std::collections::BTreeMap::new();
                if let Ok(st) = self.get(&format!("/v1.0/m/life/devices/{id}/status"), None).await {
                    for rel in st["result"]["dpStatusRelationDTOS"].as_array().cloned().unwrap_or_default() {
                        let n = rel["dpId"].to_string();
                        let codigo = rel["statusCode"].as_str().unwrap_or_default().to_string();
                        dps.insert(n, codigo);
                    }
                }
                out.push(LampadaDaConta {
                    id,
                    nome: d["name"].as_str().unwrap_or("Lâmpada").to_string(),
                    local_key: d["local_key"].as_str().unwrap_or_default().to_string(),
                    categoria: cat,
                    dps,
                });
            }
        }
        if out.is_empty() {
            let cats: Vec<_> = categorias.into_iter().collect();
            if cats.is_empty() {
                bail!("nenhum aparelho nessa conta");
            }
            bail!("nenhuma lâmpada nessa conta (categorias encontradas: {})", cats.join(", "));
        }
        let _ = &self.user_code;
        Ok(out)
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn cifra_e_decifra_como_a_tuya() {
        let segredo = "0123456789abcdef";
        let c = cifrar(r#"{"homeId":"1"}"#, segredo);
        // o nonce (12 bytes) vira 16 caracteres de base64; a Tuya devolve nonce + cifrado num base64 só
        let nonce = B64.decode(&c[..16]).unwrap();
        let resto = B64.decode(&c[16..]).unwrap();
        let junto = B64.encode([nonce, resto].concat());
        assert_eq!(decifrar(&junto, segredo).unwrap(), r#"{"homeId":"1"}"#);
    }

    #[test]
    fn segredo_tem_16_caracteres() {
        let s = hmac_hex(b"rid", hex_md5("ridtoken").as_bytes());
        assert_eq!(s[..16].len(), 16);
    }
}
