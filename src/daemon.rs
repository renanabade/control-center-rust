//! O serviço de fundo: guarda o estado das lâmpadas, ouve os avisos delas, aplica cenas e agenda, e atende o
//! painel e a barra pelo socket.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::future::join_all;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, Mutex, RwLock};

use crate::config::{Config, LampadaCfg};
use crate::ipc::{Acao, Login, Painel, Pedido, Resposta};
use crate::lampadas::Lampada;
use crate::tuya::{cloud, udp};

pub struct Servico {
    pub config: RwLock<Config>,
    todas: RwLock<Vec<Arc<Lampada>>>,
    redes: RwLock<Vec<String>>,
    login: Mutex<Option<Login>>,
    login_tarefa: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// última vez que o painel pediu o estado: com ele aberto, as lâmpadas são lidas mais vezes
    painel_visto: Mutex<Instant>,
    ultima_busca: Mutex<Option<Instant>>,
    pub controles: crate::controles::Gerente,
}

impl Servico {
    async fn aqui(&self) -> Vec<Arc<Lampada>> {
        let redes = self.redes.read().await.clone();
        let mut out = Vec::new();
        for l in self.todas.read().await.iter() {
            let cfg = l.cfg.read().await;
            let mora = match &cfg.redes {
                None => true,
                Some(rs) => rs.iter().any(|r| redes.contains(r)),
            };
            let completa = !cfg.id.is_empty() && cfg.local_key.len() == 16;
            drop(cfg);
            l.definir_nesta_rede(mora && completa).await;
            if mora && completa {
                out.push(Arc::clone(l));
            }
        }
        out
    }

    async fn por_ids(&self, ids: &[String]) -> Vec<Arc<Lampada>> {
        if ids.is_empty() {
            return self.aqui().await;
        }
        let mut out = Vec::new();
        for l in self.todas.read().await.iter() {
            if ids.contains(&l.id().await) {
                out.push(Arc::clone(l));
            }
        }
        out
    }

    /// Recria a lista de lâmpadas a partir da config, mantendo o estado de quem já existia.
    async fn recarregar_lampadas(&self) {
        let cfgs = self.config.read().await.lampadas.clone();
        let velhas = self.todas.read().await.clone();
        let mut novas = Vec::new();
        for c in cfgs {
            let mut achou = None;
            for v in &velhas {
                if v.id().await == c.id {
                    *v.cfg.write().await = c.clone();
                    achou = Some(Arc::clone(v));
                    break;
                }
            }
            novas.push(achou.unwrap_or_else(|| Lampada::new(c)));
        }
        *self.todas.write().await = novas;
    }

    async fn salvar(&self) {
        // as mudanças de ip/versão/redes feitas pelas lâmpadas voltam para a config antes de gravar
        let mut cfg = self.config.write().await;
        for l in self.todas.read().await.iter() {
            let c = l.cfg.read().await.clone();
            if let Some(x) = cfg.lampadas.iter_mut().find(|x| x.id == c.id) {
                x.ip = c.ip;
                x.version = c.version;
                x.redes = c.redes;
            }
        }
        if let Err(e) = cfg.salvar() {
            eprintln!("não consegui gravar a configuração: {e}");
        }
    }

    /// Quem dá sinal de vida aqui mora aqui também.
    async fn adicionar_rede(&self, l: &Lampada) -> bool {
        let redes = self.redes.read().await.clone();
        let Some(atual) = redes.first().cloned() else { return false };
        let mut cfg = l.cfg.write().await;
        match &mut cfg.redes {
            None => {
                cfg.redes = Some(vec![atual]);
                true
            }
            Some(rs) if !rs.iter().any(|r| redes.contains(r)) => {
                rs.push(atual);
                true
            }
            _ => false,
        }
    }

    async fn ao_ouvir(&self, a: udp::Aviso) {
        let alvo = {
            let todas = self.todas.read().await;
            let mut alvo = None;
            for l in todas.iter() {
                if l.id().await == a.id {
                    alvo = Some(Arc::clone(l));
                }
            }
            alvo
        };
        let Some(l) = alvo else { return };
        let mut mudou = false;
        {
            let mut c = l.cfg.write().await;
            if c.ip != a.ip {
                c.ip = a.ip.clone();
                mudou = true;
            }
            if a.versao > 0.0 && (c.version - a.versao).abs() > 0.01 {
                c.version = a.versao;
                mudou = true;
            }
        }
        mudou |= self.adicionar_rede(&l).await;
        if mudou {
            self.salvar().await;
            l.atualizar(true).await;
        }
    }

    /// Nem toda lâmpada manda aviso UDP: quem continua sem IP é procurado entre os aparelhos com a porta aberta.
    async fn procurar_sem_ip(self: &Arc<Self>, agora: bool) {
        let faltando: Vec<_> = {
            let mut v = Vec::new();
            for l in self.aqui().await {
                if l.cfg.read().await.ip.is_empty() {
                    v.push(l);
                }
            }
            v
        };
        if faltando.is_empty() {
            return;
        }
        {
            let mut u = self.ultima_busca.lock().await;
            if !agora && u.is_some_and(|t| t.elapsed() < Duration::from_secs(300)) {
                return;
            }
            *u = Some(Instant::now());
        }
        let conhecidos: Vec<String> = {
            let mut v = Vec::new();
            for l in self.todas.read().await.iter() {
                v.push(l.cfg.read().await.ip.clone());
            }
            v
        };
        let candidatos: Vec<String> =
            crate::rede::vizinhos().into_iter().map(|i| i.to_string()).filter(|i| !conhecidos.contains(i)).collect();
        // varre em lotes, para não abrir centenas de conexões de uma vez
        let mut abertos = Vec::new();
        for lote in candidatos.chunks(48) {
            let r = join_all(lote.iter().map(|ip| async move { (ip.clone(), crate::tuya::proto::porta_aberta(ip).await) })).await;
            abertos.extend(r.into_iter().filter(|(_, ok)| *ok).map(|(ip, _)| ip));
        }
        for ip in abertos {
            for l in &faltando {
                if !l.cfg.read().await.ip.is_empty() {
                    continue;
                }
                for versao in [3.3, 3.5] {
                    if l.responde_em(&ip, versao).await {
                        let id = l.id().await;
                        self.ao_ouvir(udp::Aviso { id, ip: ip.clone(), versao }).await;
                        break;
                    }
                }
            }
        }
    }

    async fn painel(&self) -> Painel {
        *self.painel_visto.lock().await = Instant::now();
        let aqui = self.aqui().await;
        let _ = aqui;
        let mut lampadas = Vec::new();
        for l in self.todas.read().await.iter() {
            lampadas.push(l.estado().await);
        }
        Painel {
            lampadas,
            config: self.config.read().await.clone(),
            redes: self.redes.read().await.clone(),
            login: self.login.lock().await.clone(),
            avisos: {
                let mut v = avisos_sistema();
                v.extend(self.controles.erro.read().await.clone());
                v
            },
            controles: self.controles.lista().await,
            jogos: self.controles.jogos.estado().await.recentes,
            modo_controle: self.controles.modo_nome().await,
        }
    }

    pub async fn aplicar_cena(self: &Arc<Self>, nome: &str) -> Result<(), String> {
        let cena = self
            .config
            .read()
            .await
            .cenas
            .iter()
            .find(|c| c.nome.eq_ignore_ascii_case(nome))
            .cloned()
            .ok_or_else(|| format!("não existe a cena \"{nome}\""))?;
        if let Some((b, t)) = cena.lampada {
            join_all(self.aqui().await.iter().map(|l| async move { l.cena(b, t).await })).await;
        }
        if let Some(v) = cena.luz_noturna {
            crate::sistema::luz_noturna(v).await;
        }
        if let Some(p) = cena.tela {
            crate::sistema::brilho_tela(p).await;
        }
        if let Some(p) = cena.monitores {
            crate::sistema::brilho_monitores(p).await;
        }
        Ok(())
    }

    async fn atender(self: &Arc<Self>, p: Pedido) -> Resposta {
        match p {
            Pedido::Painel => Resposta::Painel(Box::new(self.painel().await)),
            Pedido::Lampadas { ids, acao } => {
                let ls = self.por_ids(&ids).await;
                let eu = Arc::clone(self);
                // os comandos podem demorar (lâmpada dormindo): o painel não fica esperando
                tokio::spawn(async move { eu.executar(ls, acao).await });
                Resposta::Ok
            }
            Pedido::Cena { nome } => match self.aplicar_cena(&nome).await {
                Ok(()) => Resposta::Ok,
                Err(mensagem) => Resposta::Erro { mensagem },
            },
            Pedido::SalvarConfig { config } => {
                let mut c = *config;
                // o painel não muda ip/redes/versão: esses vêm das lâmpadas
                for l in self.todas.read().await.iter() {
                    let atual = l.cfg.read().await.clone();
                    if let Some(x) = c.lampadas.iter_mut().find(|x| x.id == atual.id) {
                        if x.ip.is_empty() {
                            x.ip = atual.ip;
                        }
                        x.version = atual.version;
                        if x.redes.is_none() {
                            x.redes = atual.redes;
                        }
                    }
                }
                *self.config.write().await = c;
                self.recarregar_lampadas().await;
                self.salvar().await;
                self.controles.aplicar_config(&self.config.read().await.controles).await;
                let eu = Arc::clone(self);
                tokio::spawn(async move { eu.procurar_sem_ip(true).await });
                Resposta::Ok
            }
            Pedido::EntrarConta { user_code } => self.entrar_conta(user_code).await,
            Pedido::CancelarLogin => {
                if let Some(t) = self.login_tarefa.lock().await.take() {
                    t.abort();
                }
                *self.login.lock().await = None;
                Resposta::Ok
            }
            Pedido::Procurar => {
                let eu = Arc::clone(self);
                tokio::spawn(async move { eu.procurar_sem_ip(true).await });
                Resposta::Ok
            }
            Pedido::Telas => Resposta::Telas {
                tela: crate::sistema::brilho_tela_atual().await,
                monitores: crate::sistema::monitores().await,
                luz_noturna: crate::sistema::luz_noturna_ligada().await,
            },
            Pedido::Brilho { barramento, valor } => {
                match barramento {
                    None => crate::sistema::brilho_tela(valor).await,
                    Some(b) => crate::sistema::brilho_monitor_definir(b, valor).await,
                }
                Resposta::Ok
            }
            Pedido::LuzNoturna { ligar } => {
                crate::sistema::luz_noturna(ligar).await;
                Resposta::Ok
            }
            Pedido::TestarBluetooth { id } => {
                let Some(l) = self.por_ids(&[id]).await.into_iter().next() else {
                    return Resposta::Erro { mensagem: "lâmpada não encontrada".into() };
                };
                let c = l.cfg.read().await.clone();
                match crate::tuya::ble::ligar(&c.ble_mac, &c.local_key).await {
                    Ok(()) => Resposta::Ok,
                    Err(e) => Resposta::Erro { mensagem: e.to_string() },
                }
            }
        }
    }

    async fn executar(self: Arc<Self>, ls: Vec<Arc<Lampada>>, acao: Acao) {
        match acao {
            Acao::Alternar => {
                if ls.len() == 1 {
                    ls[0].alternar().await;
                    return;
                }
                // com alguma acesa, apaga todas; com todas apagadas, liga todas
                join_all(ls.iter().map(|l| async move {
                    if !l.estado().await.online {
                        l.atualizar(true).await;
                    }
                }))
                .await;
                let mut alguma = false;
                for l in &ls {
                    let e = l.estado().await;
                    alguma |= e.ligada && e.online;
                }
                if alguma {
                    join_all(ls.iter().map(|l| async move { l.desligar().await })).await;
                } else {
                    join_all(ls.iter().map(|l| async move { l.ligar(None).await })).await;
                }
            }
            Acao::Ligar { brilho, temperatura } => {
                let preset = brilho.map(|b| (b, temperatura.unwrap_or(50)));
                join_all(ls.iter().map(|l| async move { l.ligar(preset).await })).await;
            }
            Acao::Desligar => {
                join_all(ls.iter().map(|l| async move { l.desligar().await })).await;
            }
            Acao::Brilho { valor } => {
                join_all(ls.iter().map(|l| async move { l.ajustar(Some(valor), None, None).await })).await;
            }
            Acao::Temperatura { valor } => {
                join_all(ls.iter().map(|l| async move { l.ajustar(None, Some(valor), None).await })).await;
            }
            Acao::Cor { matiz, saturacao } => {
                join_all(ls.iter().map(|l| async move { l.ajustar(None, None, Some((matiz, saturacao))).await })).await;
            }
            Acao::Timer { minutos } => {
                join_all(ls.iter().map(|l| async move { l.timer(minutos).await })).await;
            }
        }
    }

    async fn entrar_conta(self: &Arc<Self>, user_code: String) -> Resposta {
        let user_code = user_code.trim().to_string();
        if user_code.is_empty() {
            return Resposta::Erro { mensagem: "preencha o User Code".into() };
        }
        let (token, qr) = match cloud::pedir_qr(&user_code).await {
            Ok(x) => x,
            Err(e) => return Resposta::Erro { mensagem: e.to_string() },
        };
        *self.login.lock().await = Some(Login {
            qr: qr.clone(),
            mensagem: "Escaneie com o Smart Life (Eu → ícone de scan) e confirme no celular".into(),
            ..Default::default()
        });
        let eu = Arc::clone(self);
        let tarefa = tokio::spawn(async move {
            let fim = |mensagem: String, erro: bool| Login { qr: String::new(), mensagem, terminado: true, erro };
            let r = async {
                let sessao = cloud::esperar_login(&token, &user_code, Duration::from_secs(180)).await?;
                if let Some(l) = eu.login.lock().await.as_mut() {
                    l.qr.clear();
                    l.mensagem = "Confirmado! Buscando as lâmpadas da conta…".into();
                }
                sessao.lampadas().await
            }
            .await;
            match r {
                Ok(lista) => {
                    let n = lista.len();
                    {
                        let mut cfg = eu.config.write().await;
                        cfg.user_code = user_code.clone();
                        for d in lista {
                            match cfg.lampadas.iter_mut().find(|x| x.id == d.id) {
                                Some(x) => {
                                    x.nome = d.nome;
                                    x.local_key = d.local_key;
                                    x.categoria = d.categoria;
                                    x.dps = d.dps;
                                }
                                None => cfg.lampadas.push(LampadaCfg {
                                    id: d.id,
                                    nome: d.nome,
                                    local_key: d.local_key,
                                    version: 3.3,
                                    categoria: d.categoria,
                                    dps: d.dps,
                                    ..Default::default()
                                }),
                            }
                        }
                    }
                    eu.recarregar_lampadas().await;
                    eu.salvar().await;
                    *eu.login.lock().await = Some(fim(format!("Pronto: {n} lâmpada(s) encontrada(s). Procurando na rede…"), false));
                    eu.procurar_sem_ip(true).await;
                }
                Err(e) => *eu.login.lock().await = Some(fim(format!("Não deu certo: {e}"), true)),
            }
        });
        *self.login_tarefa.lock().await = Some(tarefa);
        Resposta::Login { qr }
    }
}

/// Verifica (a cada vez que o painel pede) se o firewall deixa os avisos das lâmpadas entrarem.
fn avisos_sistema() -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(s) = std::fs::read_to_string("/etc/ufw/user.rules") {
        if !s.contains("--dport 6666:6667") && !s.contains("--dport 6667") {
            v.push("O firewall bloqueia os avisos das lâmpadas (UDP 6666/6667): elas só são achadas pela busca lenta, que demora mais. Use o botão acima.".into());
        }
    }
    v
}

pub async fn rodar() -> Result<()> {
    let config = Config::carregar()?;
    let sock = crate::config::socket();
    // um serviço só: se outro já atende, sai
    if tokio::net::UnixStream::connect(&sock).await.is_ok() {
        anyhow::bail!("o serviço já está rodando");
    }
    let _ = std::fs::remove_file(&sock);
    let ouvinte = UnixListener::bind(&sock)?;

    let svc = Arc::new(Servico {
        config: RwLock::new(config.clone()),
        todas: RwLock::new(Vec::new()),
        redes: RwLock::new(crate::rede::atuais()),
        login: Mutex::new(None),
        login_tarefa: Mutex::new(None),
        painel_visto: Mutex::new(Instant::now() - Duration::from_secs(3600)),
        ultima_busca: Mutex::new(None),
        controles: crate::controles::Gerente::new(config.controles.clone()),
    });
    svc.recarregar_lampadas().await;

    // avisos UDP
    let (tx, mut rx) = mpsc::unbounded_channel();
    udp::ouvir(tx);
    {
        let svc = Arc::clone(&svc);
        tokio::spawn(async move {
            while let Some(a) = rx.recv().await {
                svc.ao_ouvir(a).await;
            }
        });
    }

    // troca de rede, leitura periódica das lâmpadas e busca de quem está sem IP
    {
        let svc = Arc::clone(&svc);
        tokio::spawn(async move {
            let mut ultima_leitura = Instant::now() - Duration::from_secs(3600);
            loop {
                let novas = crate::rede::atuais();
                if novas != *svc.redes.read().await {
                    *svc.redes.write().await = novas;
                    svc.procurar_sem_ip(true).await;
                }
                // com o painel aberto, lê a cada 3 s; fechado, a cada minuto (para a barra e as cenas)
                let aberto = svc.painel_visto.lock().await.elapsed() < Duration::from_secs(5);
                let intervalo = if aberto { Duration::from_secs(3) } else { Duration::from_secs(60) };
                if ultima_leitura.elapsed() >= intervalo {
                    ultima_leitura = Instant::now();
                    let aqui = svc.aqui().await;
                    let muitas = aqui.len() > 1;
                    join_all(aqui.iter().map(|l| async move { l.atualizar(muitas).await })).await;
                    svc.procurar_sem_ip(false).await;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    crate::agenda::iniciar(Arc::clone(&svc));
    svc.controles.iniciar().await;
    if let Some(mut rx) = svc.controles.mudancas().await {
        let svc = Arc::clone(&svc);
        tokio::spawn(async move {
            while let Some(c) = rx.recv().await {
                svc.config.write().await.controles = c;
                svc.salvar().await;
            }
        });
    }

    // a primeira busca, logo no início
    {
        let svc = Arc::clone(&svc);
        tokio::spawn(async move { svc.procurar_sem_ip(true).await });
    }

    loop {
        let (s, _) = ouvinte.accept().await?;
        let svc = Arc::clone(&svc);
        tokio::spawn(async move {
            let (r, mut w) = s.into_split();
            let mut linhas = BufReader::new(r).lines();
            while let Ok(Some(l)) = linhas.next_line().await {
                let resp = match serde_json::from_str::<Pedido>(&l) {
                    Ok(p) => svc.atender(p).await,
                    Err(e) => Resposta::Erro { mensagem: format!("pedido inválido: {e}") },
                };
                let mut out = serde_json::to_string(&resp).unwrap_or_default();
                out.push('\n');
                if w.write_all(out.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
    }
}
