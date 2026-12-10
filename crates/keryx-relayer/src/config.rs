//! Relayer configuration, loaded from YAML + environment overrides.

use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Clone, Deserialize)]
pub struct RelayerConfig {
    pub keryx: KeryxConfig,
    pub solana: SolanaConfig,
    pub guardian: GuardianConfig,
    /// Path to the processed-attestation state file (survives restarts).
    #[serde(default = "default_state_file")]
    pub state_file: String,
    /// Inference-oracle settings; required only for `inference-relayer`.
    #[serde(default)]
    pub gateway: Option<GatewayConfig>,
}

/// Settings for the Solana ⇄ Keryx inference oracle relayer.
#[derive(Debug, Clone, Deserialize)]
pub struct GatewayConfig {
    /// Base URL of the keryx-gateway HTTP API (e.g. http://127.0.0.1:8788).
    pub url: String,
    /// Bearer token (KERYX_GATEWAY_API_KEY on the gateway).
    pub api_key: String,
    /// Deployed keryx-inference program id (base58).
    pub inference_program_id: String,
    /// How often to scan for open requests, seconds.
    #[serde(default = "default_poll_secs")]
    pub poll_interval_secs: u64,
}

fn default_poll_secs() -> u64 {
    5
}

fn default_state_file() -> String {
    "relayer-state.txt".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct KeryxConfig {
    /// gRPC endpoint of the keryxd node, e.g. `192.168.4.204:22210` (testnet).
    pub rpc_address: String,
    /// wRPC Borsh endpoint, e.g. `192.168.4.204:23210`. Used by the wallet
    /// (deposit tool); defaults to `rpc_address` host with port 23210.
    #[serde(default)]
    pub wrpc_address: Option<String>,
    /// Network id: `testnet-10`, `mainnet`, `devnet`, ...
    pub network: String,
    /// Bridge deposit address (multisig) that watchers scan deposits to.
    pub bridge_address: String,
    /// Confirmations (in virtual-chain depth) before a deposit is attested.
    pub required_confirmations: u64,
    /// Poll interval in seconds when streaming subscriptions are unavailable.
    pub poll_interval_secs: u64,
}

impl KeryxConfig {
    /// wRPC Borsh endpoint, defaulting to the gRPC host on the default
    /// testnet wRPC port (23210).
    pub fn wrpc_address(&self) -> String {
        self.wrpc_address.clone().unwrap_or_else(|| {
            let host = self
                .rpc_address
                .rsplit_once(':')
                .map(|(h, _)| h)
                .unwrap_or(&self.rpc_address);
            format!("{host}:23210")
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SolanaConfig {
    /// e.g. `https://api.devnet.solana.com`
    pub rpc_url: String,
    /// Deployed keryx-bridge program id (base58).
    pub program_id: String,
    /// Base58 secret key of the fee payer (testnet: fine to keep in config).
    pub fee_payer_keypair: String,
    /// Max compute-unit price in micro-lamports for mint txs.
    pub priority_fee_micro_lamports: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GuardianConfig {
    /// This guardian's index in the on-chain guardian set.
    pub index: u8,
    /// Path to a file containing this guardian's 32-byte ed25519 seed (hex).
    pub key_file: String,
    /// Public keys (hex, 32 bytes) of the full guardian set, in index order.
    pub guardian_pubkeys: Vec<String>,
    /// M-of-N threshold required by the on-chain program.
    pub threshold: u8,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config: {0}")]
    Read(#[from] config::ConfigError),
    #[error("invalid guardian pubkey #{index}: {reason}")]
    InvalidGuardianPubkey { index: usize, reason: String },
    #[error("guardian threshold {threshold} exceeds guardian count {count}")]
    ThresholdTooHigh { threshold: u8, count: usize },
    #[error("guardian index {index} out of bounds (set has {count} guardians)")]
    IndexOutOfBounds { index: u8, count: usize },
}

impl RelayerConfig {
    pub fn load(path: &str) -> Result<Self, ConfigError> {
        let cfg = config::Config::builder()
            .add_source(config::File::with_name(path))
            .add_source(config::Environment::with_prefix("KERYX_BRIDGE").separator("__"))
            .build()?;
        let me: Self = cfg.try_deserialize()?;
        me.validate()?;
        Ok(me)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        for (i, pk) in self.guardian.guardian_pubkeys.iter().enumerate() {
            let bytes = hex::decode(pk).map_err(|e| ConfigError::InvalidGuardianPubkey {
                index: i,
                reason: e.to_string(),
            })?;
            if bytes.len() != 32 {
                return Err(ConfigError::InvalidGuardianPubkey {
                    index: i,
                    reason: format!("expected 32 bytes, got {}", bytes.len()),
                });
            }
        }
        let count = self.guardian.guardian_pubkeys.len();
        if self.guardian.threshold as usize > count {
            return Err(ConfigError::ThresholdTooHigh {
                threshold: self.guardian.threshold,
                count,
            });
        }
        if self.guardian.index as usize >= count {
            return Err(ConfigError::IndexOutOfBounds {
                index: self.guardian.index,
                count,
            });
        }
        Ok(())
    }

    /// Guardian set as raw 32-byte keys, in index order.
    pub fn guardian_key_bytes(&self) -> Vec<[u8; 32]> {
        self.guardian
            .guardian_pubkeys
            .iter()
            .map(|pk| {
                let b = hex::decode(pk).expect("validated at load");
                let mut out = [0u8; 32];
                out.copy_from_slice(&b);
                out
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_yaml() -> String {
        let pks: Vec<String> = (0..3)
            .map(|i| hex::encode([i as u8 + 1; 32]))
            .collect();
        format!(
            r#"
keryx:
  rpc_address: "127.0.0.1:23210"
  network: "testnet-10"
  bridge_address: "keryxtest:qqbridge"
  required_confirmations: 20
  poll_interval_secs: 5
solana:
  rpc_url: "https://api.devnet.solana.com"
  program_id: "Bridge111111111111111111111111111111111111"
  fee_payer_keypair: "not-a-real-key"
  priority_fee_micro_lamports: 10000
guardian:
  index: 0
  key_file: "/tmp/guardian-0.key"
  guardian_pubkeys: {pks:?}
  threshold: 2
"#,
            pks = pks
        )
    }

    #[test]
    fn loads_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, sample_yaml()).unwrap();
        let cfg = RelayerConfig::load(path.to_str().unwrap()).unwrap();
        assert_eq!(cfg.guardian.threshold, 2);
        assert_eq!(cfg.guardian_key_bytes().len(), 3);
    }

    #[test]
    fn rejects_threshold_above_guardian_count() {
        let yaml = sample_yaml().replace("threshold: 2", "threshold: 9");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, yaml).unwrap();
        let err = RelayerConfig::load(path.to_str().unwrap()).unwrap_err();
        assert!(matches!(err, ConfigError::ThresholdTooHigh { .. }));
    }

    #[test]
    fn rejects_bad_pubkey_hex() {
        let yaml = sample_yaml().replace(
            &format!("\"{}\"", hex::encode([1u8; 32])),
            "\"zzzz\"",
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, yaml).unwrap();
        let err = RelayerConfig::load(path.to_str().unwrap()).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidGuardianPubkey { .. }));
    }
}
