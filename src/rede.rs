//! Em que lugar o notebook está, para mostrar só as lâmpadas de lá.
//!
//! O lugar é o MAC do roteador: não muda entre 2,4 e 5 GHz nem entre cabo e Wi-Fi da mesma casa, e dois roteadores
//! com o mesmo nome de rede continuam sendo lugares diferentes. VPN não é lugar.

use std::net::Ipv4Addr;

/// Interfaces que não contam como "lugar".
fn eh_virtual(nome: &str) -> bool {
    ["lo", "tun", "tap", "wg", "tailscale", "docker", "br-", "veth", "virbr", "vboxnet", "vmnet", "zt"]
        .iter()
        .any(|p| nome.starts_with(p))
}

/// (interface, gateway) das rotas padrão das interfaces físicas.
fn gateways() -> Vec<(String, Ipv4Addr)> {
    let Ok(t) = std::fs::read_to_string("/proc/net/route") else { return vec![] };
    t.lines()
        .skip(1)
        .filter_map(|l| {
            let c: Vec<&str> = l.split_whitespace().collect();
            if c.len() < 3 || c[1] != "00000000" || eh_virtual(c[0]) {
                return None;
            }
            let gw = u32::from_str_radix(c[2], 16).ok()?;
            Some((c[0].to_string(), Ipv4Addr::from(gw.swap_bytes())))
        })
        .collect()
}

fn mac_de(ip: Ipv4Addr) -> Option<String> {
    let t = std::fs::read_to_string("/proc/net/arp").ok()?;
    t.lines().skip(1).find_map(|l| {
        let c: Vec<&str> = l.split_whitespace().collect();
        (c.len() >= 4 && c[0] == ip.to_string() && c[3] != "00:00:00:00:00:00").then(|| c[3].replace(':', "").to_uppercase())
    })
}

/// As redes em que o notebook está agora ("gw:MAC", ou "ip:IP" se o ARP ainda não respondeu).
pub fn atuais() -> Vec<String> {
    let mut ids: Vec<String> = gateways()
        .into_iter()
        .map(|(_, gw)| match mac_de(gw) {
            Some(mac) => format!("gw:{mac}"),
            None => format!("ip:{gw}"),
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Os outros endereços das redes locais (só redes de /22 a /30: varrer mais que isso não compensa).
pub fn vizinhos() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    let gws = gateways();
    let Ok(saida) = std::process::Command::new("ip").args(["-4", "-o", "addr", "show"]).output() else { return out };
    for l in String::from_utf8_lossy(&saida.stdout).lines() {
        let c: Vec<&str> = l.split_whitespace().collect();
        if c.len() < 4 || !gws.iter().any(|(i, _)| i == c[1]) {
            continue;
        }
        let Some((ip, pre)) = c[3].split_once('/') else { continue };
        let (Ok(ip), Ok(pre)) = (ip.parse::<Ipv4Addr>(), pre.parse::<u32>()) else { continue };
        if !(22..31).contains(&pre) {
            continue;
        }
        let meu = u32::from(ip);
        let mascara = u32::MAX << (32 - pre);
        for h in 1..!mascara {
            let v = (meu & mascara) | h;
            if v != meu {
                out.push(Ipv4Addr::from(v));
            }
        }
    }
    out
}

#[cfg(test)]
mod testes {
    #[test]
    fn virtual_nao_conta() {
        assert!(super::eh_virtual("wg0"));
        assert!(super::eh_virtual("tailscale0"));
        assert!(!super::eh_virtual("wlan0"));
        assert!(!super::eh_virtual("enp3s0"));
    }
}
