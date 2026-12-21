//! Configuração persistente (TOML em `~/.config/vibrance-kde/config.toml`).
//!
//! Equivale ao par `vibranceGUI.ini` + `applicationData.xml` do original.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Nível neutro: 0% é o padrão do monitor, sem nenhuma alteração.
pub const LEVEL_NEUTRAL: u8 = 0;
/// Nível máximo: 100%.
pub const LEVEL_MAX: u8 = 100;
/// Saturação (fator) que o nível máximo atinge no modo SDR.
pub const SDR_MAX_FACTOR: f64 = 4.0;

/// Versão da escala dos níveis gravada no arquivo.
/// * 1: escala herdada do vibranceGUI, de 50% (normal) a 200% (4x).
/// * 2: escala atual, de 0% (normal) a 100% (máximo).
const SCALE_CURRENT: u8 = 2;

/// Converte o nível (0..=100) em fator de saturação no SDR (1.0..=4.0), de forma linear.
pub fn level_to_factor(level: u8) -> f64 {
    let t = f64::from(level.clamp(LEVEL_NEUTRAL, LEVEL_MAX)) / f64::from(LEVEL_MAX);
    1.0 + (SDR_MAX_FACTOR - 1.0) * t
}

/// Converte um nível da escala antiga (50..=200) para a atual (0..=100), mantendo a mesma
/// saturação: 50 -> 0, 100 (2x) -> 33, 200 (4x) -> 100.
fn migrate_level_v1(old: u8) -> u8 {
    let t = f64::from(old.clamp(50, 200) - 50) / 150.0;
    (t * f64::from(LEVEL_MAX)).round() as u8
}

fn legacy_scale() -> u8 {
    1 // arquivo sem o campo `scale` foi escrito na escala antiga
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
}

impl std::fmt::Display for Resolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{} @ {} Hz", self.width, self.height, self.refresh)
    }
}

/// Perfil de um programa (equivale a `ApplicationSetting`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppProfile {
    /// Nome exibido.
    pub name: String,
    /// Nome do processo (sem `.exe`, sem diferenciar maiúsculas) ou classe da janela.
    pub process: String,
    /// Nível de vibrance dentro do jogo (0..=100).
    #[serde(default = "default_ingame_level")]
    pub level: u8,
    /// Trocar a resolução do monitor enquanto o jogo estiver em foco.
    #[serde(default)]
    pub change_resolution: bool,
    #[serde(default)]
    pub resolution: Option<Resolution>,
}

fn default_ingame_level() -> u8 {
    20
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Versão da escala dos níveis (veja `SCALE_CURRENT`). Um arquivo sem este campo é da
    /// escala antiga e é convertido ao carregar.
    #[serde(default = "legacy_scale")]
    pub scale: u8,
    /// Liga/desliga a observação de janelas.
    pub enabled: bool,
    /// Nível usado fora dos jogos ("Windows Vibrance Level").
    pub windows_level: u8,
    /// Só mexer no monitor principal.
    pub affect_primary_only: bool,
    /// Nunca trocar a resolução de nenhum monitor.
    pub never_switch_resolution: bool,
    pub apps: Vec<AppProfile>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            scale: SCALE_CURRENT,
            enabled: true,
            windows_level: LEVEL_NEUTRAL,
            affect_primary_only: false,
            never_switch_resolution: false,
            apps: Vec::new(),
        }
    }
}

impl Config {
    pub fn dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("vibrance-kde")
    }

    pub fn path() -> PathBuf {
        Self::dir().join("config.toml")
    }

    /// Lê a configuração; arquivo ausente ou inválido gera os valores padrão.
    pub fn load() -> Self {
        match std::fs::read_to_string(Self::path()) {
            Ok(text) => match toml::from_str::<Config>(&text) {
                Ok(mut cfg) => {
                    cfg.migrate();
                    cfg.sanitize();
                    cfg
                }
                Err(e) => {
                    log::warn!("config inválida ({e}); usando padrão");
                    Config::default()
                }
            },
            Err(_) => Config::default(),
        }
    }

    /// Converte uma configuração da escala antiga (50..=200) para a atual (0..=100).
    /// Só acontece em memória; o arquivo é regravado na próxima vez que alguém salvar.
    pub fn migrate(&mut self) {
        if self.scale >= SCALE_CURRENT {
            return;
        }
        self.windows_level = migrate_level_v1(self.windows_level);
        for app in &mut self.apps {
            app.level = migrate_level_v1(app.level);
        }
        self.scale = SCALE_CURRENT;
    }

    /// Mantém todos os valores em faixas válidas.
    pub fn sanitize(&mut self) {
        self.windows_level = self.windows_level.clamp(LEVEL_NEUTRAL, LEVEL_MAX);
        for app in &mut self.apps {
            app.level = app.level.clamp(LEVEL_NEUTRAL, LEVEL_MAX);
        }
    }

    /// Grava de forma atômica (arquivo temporário + rename).
    pub fn save(&self) -> Result<()> {
        let dir = Self::dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("criando {}", dir.display()))?;
        let text = toml::to_string_pretty(self).context("serializando config")?;
        let tmp = dir.join("config.toml.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("escrevendo {}", tmp.display()))?;
        std::fs::rename(&tmp, Self::path()).context("substituindo config.toml")?;
        Ok(())
    }

    /// Procura o perfil que corresponde a algum dos nomes candidatos do processo.
    pub fn find_profile(&self, candidates: &[String]) -> Option<&AppProfile> {
        self.apps
            .iter()
            .find(|a| candidates.iter().any(|c| names_match(&a.process, c)))
    }
}

/// Compara nomes de processo sem diferenciar maiúsculas e ignorando `.exe`.
pub fn names_match(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let s = s.trim().to_lowercase();
        s.strip_suffix(".exe").map(str::to_owned).unwrap_or(s)
    };
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factor_mapping() {
        assert!((level_to_factor(0) - 1.0).abs() < 1e-9); // 0% = padrão do monitor
        assert!((level_to_factor(50) - 2.5).abs() < 1e-9);
        assert!((level_to_factor(100) - 4.0).abs() < 1e-9);
        assert!((level_to_factor(150) - 4.0).abs() < 1e-9); // acima do máximo é limitado
        // cresce sempre, sem degraus: cada ponto da barra aumenta a saturação
        for l in 0..100u8 {
            assert!(level_to_factor(l + 1) > level_to_factor(l));
        }
    }

    #[test]
    fn old_scale_is_converted_keeping_the_same_saturation() {
        // saturação antiga = nível/50; nova = 1 + 3*nível/100
        for old in [50u8, 60, 75, 80, 100, 120, 150, 200] {
            let before = f64::from(old) / 50.0;
            let after = level_to_factor(migrate_level_v1(old));
            assert!((before - after).abs() < 0.03, "old={old}: {before} vs {after}");
        }
        assert_eq!(migrate_level_v1(50), 0);
        assert_eq!(migrate_level_v1(100), 33);
        assert_eq!(migrate_level_v1(200), 100);
        assert_eq!(migrate_level_v1(0), 0); // fora da faixa antiga: limitado
        assert_eq!(migrate_level_v1(255), 100);
    }

    #[test]
    fn file_without_scale_is_treated_as_old_and_converted() {
        let mut cfg: Config = toml::from_str(
            "windows_level = 60\n[[apps]]\nname = \"a\"\nprocess = \"a\"\nlevel = 100\n",
        )
        .unwrap();
        assert_eq!(cfg.scale, 1, "sem o campo `scale` o arquivo é da escala antiga");
        cfg.migrate();
        assert_eq!(cfg.scale, SCALE_CURRENT);
        assert_eq!(cfg.windows_level, 7); // 60 antigo = 1,2x
        assert_eq!(cfg.apps[0].level, 33); // 100 antigo = 2x
        // migrar de novo não converte outra vez
        cfg.migrate();
        assert_eq!(cfg.apps[0].level, 33);
    }

    #[test]
    fn file_with_current_scale_is_not_converted() {
        let mut cfg: Config = toml::from_str(
            "scale = 2\nwindows_level = 30\n[[apps]]\nname = \"a\"\nprocess = \"a\"\nlevel = 80\n",
        )
        .unwrap();
        cfg.migrate();
        assert_eq!(cfg.windows_level, 30);
        assert_eq!(cfg.apps[0].level, 80);
    }

    #[test]
    fn matching_ignores_case_and_exe() {
        assert!(names_match("CS2", "cs2"));
        assert!(names_match("game.exe", "Game"));
        assert!(!names_match("", ""));
        assert!(!names_match("cs2", "csgo"));
    }

    #[test]
    fn roundtrip_toml() {
        let mut cfg = Config::default();
        cfg.apps.push(AppProfile {
            name: "CS2".into(),
            process: "cs2".into(),
            level: 40,
            change_resolution: true,
            resolution: Some(Resolution { width: 1920, height: 1080, refresh: 144 }),
        });
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("scale = 2"), "a escala é gravada no arquivo");
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg, back);
        assert_eq!(back.scale, SCALE_CURRENT);
        assert_eq!(back.find_profile(&["CS2".to_string()]).unwrap().level, 40);
    }

    #[test]
    fn levels_above_the_maximum_are_limited() {
        let mut cfg: Config = toml::from_str(
            "scale = 2\nwindows_level = 180\n[[apps]]\nname = \"a\"\nprocess = \"a\"\nlevel = 250\n",
        )
        .unwrap();
        cfg.sanitize();
        assert_eq!(cfg.windows_level, 100);
        assert_eq!(cfg.apps[0].level, 100);
    }

    #[test]
    fn partial_toml_uses_defaults() {
        let cfg: Config = toml::from_str("scale = 2\nwindows_level = 60").unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.windows_level, 60);
    }
}
