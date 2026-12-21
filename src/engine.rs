//! Motor de decisão: reage à janela em foco e aplica vibrance/resolução.
//!
//! Reproduz o laço do vibranceGUI (`OnWinEventHook`):
//! * janela de um programa cadastrado em foco  -> nível "ingame" no monitor dela
//! * qualquer outra janela                      -> nível "Windows" em todos os monitores
//! * ao encerrar                                -> restaura o estado original

use crate::config::{AppProfile, Config, Resolution, LEVEL_MAX, LEVEL_NEUTRAL};
use crate::kscreen::{self, ColorState, Method, OutputInfo, Via};
use crate::procinfo::{self, WindowInfo};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::{mpsc, oneshot, watch};

/// Marca um monitor que já tinha um perfil nosso ao iniciar (sessão anterior interrompida).
const STALE_LEVEL: u8 = 255;

pub enum Event {
    /// Janela em foco mudou.
    Window(WindowInfo),
    /// Lista de janelas abertas (para o "explorador de processos" da GUI).
    WindowList(Vec<WindowInfo>),
    /// Recarregar o arquivo de configuração.
    Reload,
    SetEnabled(bool),
    /// Pré-visualização do nível; `None` encerra.
    Preview(Option<u8>),
    KwinConnected(bool),
    ListWindows(oneshot::Sender<Vec<WindowInfo>>),
    /// Restaura tudo e encerra o motor.
    Shutdown(oneshot::Sender<()>),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct OutputStatus {
    pub name: String,
    pub level: u8,
    pub primary: bool,
    /// Método em uso: "icc" ou "gamut" (intensidade de cor, com HDR).
    #[serde(default)]
    pub via: Option<String>,
    /// Por que o vibrance não funciona neste monitor, se for o caso.
    #[serde(default)]
    pub unsupported: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Status {
    pub enabled: bool,
    pub kwin_connected: bool,
    pub active_app: Option<String>,
    pub active_level: u8,
    pub windows_level: u8,
    pub outputs: Vec<OutputStatus>,
    pub error: Option<String>,
}

struct Touched {
    /// Nível aplicado agora.
    level: u8,
    /// Estado de cor antes de mexermos.
    original: ColorState,
    /// Modo de vídeo a restaurar, se trocamos a resolução.
    saved_mode: Option<String>,
    /// Arquivo de perfil que o KWin está usando agora (o único que não pode ser apagado).
    profile: Option<std::path::PathBuf>,
    /// Método de vibrance aplicado agora (para desfazê-lo ao trocar de método ou sair).
    via: Option<Via>,
}

#[derive(PartialEq, Clone)]
struct Key {
    app: Option<String>,
    output: String,
    enabled: bool,
    generation: u64,
    preview: Option<u8>,
}

pub struct Engine {
    cfg: Config,
    generation: u64,
    window: WindowInfo,
    windows: Vec<WindowInfo>,
    active: Option<AppProfile>,
    preview: Option<u8>,
    kwin_connected: bool,
    touched: HashMap<String, Touched>,
    last_key: Option<Key>,
    error: Option<String>,
    status_tx: watch::Sender<Status>,
    /// (monitor, HDR, gama ampla) vistos na última aplicação, para detectar mudanças.
    display_sig: Vec<(String, bool, bool)>,
    /// Monitores cuja "intensidade de cor" nós alteramos e ainda não devolvemos ao usuário.
    /// Enquanto estiver aqui, o valor lido do monitor não é confiável como "original".
    gamut_altered: std::collections::HashSet<String>,
}

fn state_file() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("vibrance-kde")
        .join("originals.json")
}

fn load_saved_originals() -> HashMap<String, ColorState> {
    std::fs::read_to_string(state_file())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

impl Engine {
    pub fn new(cfg: Config, status_tx: watch::Sender<Status>) -> Self {
        Self {
            cfg,
            generation: 0,
            window: WindowInfo::default(),
            windows: Vec::new(),
            active: None,
            preview: None,
            kwin_connected: false,
            touched: HashMap::new(),
            last_key: None,
            error: None,
            status_tx,
            display_sig: Vec::new(),
            gamut_altered: std::collections::HashSet::new(),
        }
    }

    /// Há vibrance aplicado ou um jogo em foco: vale vigiar o HDR/gama ampla.
    fn watching(&self) -> bool {
        self.cfg.enabled && (self.active.is_some() || !self.touched.is_empty())
    }

    /// Reavalia se o HDR ou a gama ampla mudaram (ex.: atalho de HDR do Plasma com o jogo aberto).
    async fn check_display_mode(&mut self) {
        match kscreen::display_signature().await {
            Ok(sig) if sig != self.display_sig => {
                log::info!("modo de exibição mudou (HDR/gama ampla); reaplicando");
                self.last_key = None;
                self.reconcile().await;
            }
            Ok(_) => {}
            Err(e) => log::debug!("checagem do modo de exibição falhou: {e:#}"),
        }
    }

    pub async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Event>) {
        self.reconcile().await;
        // Intervalo da vigilância de HDR/gama ampla. A variável existe para os testes
        // automatizados; no uso normal vale o padrão de 10 s.
        let secs = std::env::var("VIBRANCE_KDE_DISPLAY_POLL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(10);
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(secs));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await; // o primeiro tick é imediato
        loop {
            let first = tokio::select! {
                ev = rx.recv() => match ev {
                    Some(ev) => ev,
                    None => break,
                },
                _ = tick.tick(), if self.watching() => {
                    self.check_display_mode().await;
                    continue;
                }
            };
            let mut shutdown: Option<oneshot::Sender<()>> = None;
            let mut pending = Some(first);
            // junta eventos em rajada (ex.: telas de abertura do jogo) numa só aplicação
            while let Some(ev) = pending.take() {
                if let Some(done) = self.handle(ev) {
                    shutdown = Some(done);
                    break;
                }
                pending = rx.try_recv().ok();
            }
            if let Some(done) = shutdown {
                self.restore_all().await;
                let _ = done.send(());
                return;
            }
            self.reconcile_if_needed().await;
        }
        self.restore_all().await;
    }

    /// Trata um evento; devolve o canal de confirmação se for pedido de encerramento.
    fn handle(&mut self, ev: Event) -> Option<oneshot::Sender<()>> {
        match ev {
            Event::Window(w) => {
                self.window = w;
                self.refresh_active();
            }
            Event::WindowList(list) => self.windows = list,
            Event::Reload => {
                self.cfg = Config::load();
                self.generation += 1;
                self.refresh_active();
            }
            Event::SetEnabled(on) => {
                self.cfg.enabled = on;
                if let Err(e) = self.cfg.save() {
                    log::warn!("não foi possível salvar a config: {e:#}");
                }
                self.generation += 1;
            }
            Event::Preview(level) => self.preview = level,
            Event::KwinConnected(c) => {
                self.kwin_connected = c;
                self.publish(None);
            }
            Event::ListWindows(reply) => {
                let _ = reply.send(self.windows.clone());
            }
            Event::Shutdown(done) => return Some(done),
        }
        None
    }

    fn refresh_active(&mut self) {
        let cands = procinfo::candidates(&self.window);
        self.active = self.cfg.find_profile(&cands).cloned();
        if let Some(a) = &self.active {
            log::info!("janela em foco corresponde a '{}' ({})", a.name, a.process);
        }
    }

    fn key(&self) -> Key {
        Key {
            app: self.active.as_ref().map(|a| a.process.clone()),
            output: self.window.output.clone(),
            enabled: self.cfg.enabled,
            generation: self.generation,
            preview: self.preview,
        }
    }

    async fn reconcile_if_needed(&mut self) {
        let key = self.key();
        if self.last_key.as_ref() == Some(&key) && self.error.is_none() {
            return;
        }
        self.reconcile().await;
    }

    async fn reconcile(&mut self) {
        let key = self.key();
        match self.try_reconcile().await {
            Ok(outs) => {
                self.error = None;
                self.last_key = Some(key);
                self.publish(Some(&outs));
            }
            Err(e) => {
                log::error!("falha ao aplicar: {e:#}");
                self.error = Some(format!("{e:#}"));
                self.last_key = None;
                self.publish(None);
            }
        }
    }

    async fn try_reconcile(&mut self) -> Result<Vec<OutputInfo>> {
        let outs = kscreen::list_outputs().await?;

        // adota monitores que ficaram com perfil nosso de uma sessão interrompida
        let saved = load_saved_originals();
        for o in &outs {
            // perfil ICC nosso ainda ativo
            let stale_icc = o.stale_profile;
            // intensidade de cor alterada por nós: há original em disco, o HDR está ligado e
            // o valor atual difere dele
            let stale_gamut = o.hdr
                && saved
                    .get(&o.name)
                    .and_then(|c| c.sdr_gamut)
                    .is_some_and(|g| o.sdr_gamut != Some(g));
            if !(stale_icc || stale_gamut) {
                continue;
            }
            self.touched.entry(o.name.clone()).or_insert_with(|| Touched {
                level: STALE_LEVEL,
                original: saved.get(&o.name).cloned().unwrap_or_else(ColorState::neutral),
                saved_mode: None,
                profile: None,
                via: Some(if stale_icc { Via::Icc } else { Via::Gamut }),
            });
        }

        let enabled = self.cfg.enabled;
        let app = if enabled { self.active.clone() } else { None };
        let primary_only = self.cfg.affect_primary_only;
        let capable = |o: &&OutputInfo| o.via().is_some() && (!primary_only || o.primary);
        let managed: Vec<&OutputInfo> = outs.iter().filter(capable).collect();

        // monitor onde o jogo está (ou o principal, se a janela não informou)
        let game_out: Option<String> = outs
            .iter()
            .find(|o| !self.window.output.is_empty() && o.name == self.window.output)
            .or_else(|| outs.iter().find(|o| o.primary))
            .or_else(|| outs.first())
            .map(|o| o.name.clone());

        let mut want: HashMap<String, u8> = HashMap::new();
        if enabled {
            for o in &managed {
                want.insert(o.name.clone(), self.cfg.windows_level);
            }
            if let (Some(a), Some(g)) = (&app, &game_out) {
                if want.contains_key(g) {
                    want.insert(g.clone(), a.level);
                }
            }
            if let Some(p) = self.preview {
                let target = game_out
                    .clone()
                    .filter(|g| want.contains_key(g))
                    .or_else(|| managed.first().map(|o| o.name.clone()));
                if let Some(t) = target {
                    want.insert(t, p.clamp(LEVEL_NEUTRAL, LEVEL_MAX));
                }
            }
        }

        let want_res: Option<(String, Resolution)> = app
            .as_ref()
            .filter(|a| a.change_resolution && !self.cfg.never_switch_resolution)
            .and_then(|a| a.resolution.clone())
            .zip(game_out.clone())
            .map(|(r, g)| (g, r));

        struct Pending {
            level: Option<u8>,
            via: Option<Option<Via>>,
            profile: Option<std::path::PathBuf>,
            original: ColorState,
            saved_mode: Option<Option<String>>,
        }
        let mut pending: HashMap<String, Pending> = HashMap::new();
        let mut args: Vec<String> = Vec::new();

        for o in &outs {
            let prev = self.touched.get(&o.name).and_then(|t| t.via);
            let cur = self.touched.get(&o.name).map_or(LEVEL_NEUTRAL, |t| t.level);
            let target = want.get(&o.name).copied().unwrap_or(LEVEL_NEUTRAL);
            let via = o.via();
            let mut original = self
                .touched
                .get(&o.name)
                .map(|t| t.original.clone())
                .unwrap_or_else(|| o.color.clone());
            // O HDR pode ter sido ligado depois de capturarmos o estado (o KDE só informa a
            // "intensidade de cor" com o HDR ligado). Enquanto NÃO a tivermos alterado, o valor
            // lido é o do usuário e deve ser guardado. Depois que alteramos, o valor lido é nosso
            // e nunca pode virar o "original"; por isso `original` só é completado uma vez.
            let gamut_untouched_by_us = prev != Some(Via::Gamut) && !self.gamut_altered.contains(&o.name);
            if original.sdr_gamut.is_none() && gamut_untouched_by_us {
                original.sdr_gamut = o.sdr_gamut;
            }
            let mut p = Pending {
                level: None,
                via: None,
                profile: None,
                original: original.clone(),
                saved_mode: None,
            };

            // trocou de método (ex.: HDR ligado no meio da sessão): desfaz o anterior
            let switched = prev.is_some() && via.is_some() && prev != via;
            if (target != cur || switched) && (via.is_some() || prev.is_some()) {
                match kscreen::level_args(&o.name, target, &original, via, prev) {
                    Ok((a, profile)) => {
                        args.extend(a);
                        p.level = Some(target);
                        p.via = Some(if target > LEVEL_NEUTRAL { via } else { None });
                        p.profile = profile;
                    }
                    Err(e) => log::error!("vibrance em {}: {e:#}", o.name),
                }
            }

            // resolução
            let saved = self.touched.get(&o.name).and_then(|t| t.saved_mode.clone());
            let want_mode = want_res
                .as_ref()
                .filter(|(n, _)| *n == o.name)
                .and_then(|(_, r)| {
                    o.modes.iter().find(|m| {
                        m.width == r.width && m.height == r.height && m.refresh.round() as u32 == r.refresh
                    })
                });
            match (want_mode, saved) {
                (Some(m), saved) => {
                    if o.current_mode_id != m.id {
                        if saved.is_none() {
                            p.saved_mode = Some(Some(o.current_mode_id.clone()));
                        }
                        args.push(format!("output.{}.mode.{}", o.name, m.id));
                    }
                }
                (None, Some(id)) => {
                    if o.modes.iter().any(|m| m.id == id) && o.current_mode_id != id {
                        args.push(format!("output.{}.mode.{id}", o.name));
                    }
                    p.saved_mode = Some(None);
                }
                (None, None) => {}
            }

            if p.level.is_some() || p.saved_mode.is_some() {
                pending.insert(o.name.clone(), p);
            }
        }

        if !args.is_empty() {
            // Write-ahead: o original vai para o disco ANTES de alterarmos o monitor. Se o
            // programa morrer entre a alteração e o fim desta função, o próximo início ainda
            // sabe qual era o valor do usuário (senão leria o nosso valor como se fosse dele).
            let upcoming: HashMap<String, ColorState> = pending
                .iter()
                .filter(|(_, p)| p.level.is_some_and(|l| l > LEVEL_NEUTRAL))
                .map(|(n, p)| (n.clone(), p.original.clone()))
                .collect();
            self.persist_originals_with(&upcoming);
            if let Err(e) = kscreen::apply(args).await {
                // nada foi alterado: regrava só o que realmente está aplicado
                self.persist_originals();
                return Err(e);
            }
        }

        for (name, p) in pending {
            let entry = self.touched.entry(name.clone()).or_insert_with(|| Touched {
                level: LEVEL_NEUTRAL,
                original: p.original.clone(),
                saved_mode: None,
                profile: None,
                via: None,
            });
            if let Some(l) = p.level {
                entry.level = l;
                entry.profile = p.profile.clone();
                // `p.original` pode ter ganhado o valor da intensidade de cor do usuário,
                // capturado no momento em que o HDR foi ligado: precisa ser guardado
                entry.original = p.original.clone();
            }
            if let Some(v) = p.via {
                // aplicamos a intensidade de cor => passa a ser um valor nosso; ao desfazer,
                // o usuário volta a ser dono dele
                if v == Some(Via::Gamut) {
                    self.gamut_altered.insert(name.clone());
                } else if p.level.is_some() {
                    self.gamut_altered.remove(&name);
                }
                entry.via = v;
            }
            if let Some(s) = p.saved_mode {
                entry.saved_mode = s;
            }
            let (level, has_mode) = (entry.level, entry.saved_mode.is_some());
            // apaga os perfis antigos, preservando o que o KWin usa agora
            kscreen::cleanup_profiles(
                &name,
                if level <= LEVEL_NEUTRAL { None } else { entry.profile.as_deref() },
            );
            if level <= LEVEL_NEUTRAL && !has_mode {
                // devolvemos tudo ao usuário (o neutro desfaz o método aplicado)
                self.gamut_altered.remove(&name);
                self.touched.remove(&name);
            }
        }
        self.persist_originals();
        let mut sig: Vec<_> = outs.iter().map(|o| (o.name.clone(), o.hdr, o.wcg)).collect();
        sig.sort();
        self.display_sig = sig;
        Ok(outs)
    }

    fn persist_originals(&self) {
        self.persist_originals_with(&HashMap::new());
    }

    /// Grava os estados originais dos monitores alterados, mais os de `extra` (monitores
    /// que estão prestes a ser alterados).
    fn persist_originals_with(&self, extra: &HashMap<String, ColorState>) {
        let file = state_file();
        let mut active: HashMap<&String, &ColorState> = self
            .touched
            .iter()
            .filter(|(_, t)| t.level != LEVEL_NEUTRAL || t.via.is_some())
            .map(|(n, t)| (n, &t.original))
            .collect();
        for (n, c) in extra {
            active.insert(n, c);
        }
        if active.is_empty() {
            let _ = std::fs::remove_file(&file);
            return;
        }
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(&active) {
            let _ = std::fs::write(&file, text);
        }
    }

    /// Restaura cor e resolução de todos os monitores que alteramos.
    async fn restore_all(&mut self) {
        if self.touched.is_empty() {
            return;
        }
        let mut args = Vec::new();
        for (name, t) in &self.touched {
            if t.level != LEVEL_NEUTRAL {
                args.extend(kscreen::undo_args(name, &t.original, t.via.unwrap_or(Via::Icc)));
            }
            if let Some(id) = &t.saved_mode {
                args.push(format!("output.{name}.mode.{id}"));
            }
        }
        if let Err(e) = kscreen::apply(args).await {
            log::error!("falha ao restaurar monitores: {e:#}");
        }
        for name in self.touched.keys() {
            kscreen::cleanup_profiles(name, None);
        }
        self.touched.clear();
        self.gamut_altered.clear();
        self.persist_originals();
        self.last_key = None;
    }

    fn publish(&self, outs: Option<&[OutputInfo]>) {
        let mut st = self.status_tx.borrow().clone();
        st.enabled = self.cfg.enabled;
        st.kwin_connected = self.kwin_connected;
        st.windows_level = self.cfg.windows_level;
        st.error = self.error.clone();
        st.active_app = if self.cfg.enabled { self.active.as_ref().map(|a| a.name.clone()) } else { None };
        if let Some(outs) = outs {
            st.outputs = outs
                .iter()
                .map(|o| OutputStatus {
                    name: o.name.clone(),
                    level: self.touched.get(&o.name).map_or(LEVEL_NEUTRAL, |t| {
                        if t.level == STALE_LEVEL { LEVEL_NEUTRAL } else { t.level }
                    }),
                    primary: o.primary,
                    via: o.via().map(|v| match v {
                        Via::Icc => "icc".to_string(),
                        Via::Gamut => "gamut".to_string(),
                    }),
                    unsupported: match o.method() {
                        Method::Unsupported(why) => Some(why.to_string()),
                        Method::Use(_) => None,
                    },
                })
                .collect();
        }
        st.active_level = st
            .outputs
            .iter()
            .map(|o| o.level)
            .max()
            .unwrap_or(self.cfg.windows_level);
        self.status_tx.send_if_modified(|cur| {
            if *cur == st {
                false
            } else {
                *cur = st;
                true
            }
        });
    }
}
