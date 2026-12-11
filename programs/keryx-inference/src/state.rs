use anchor_lang::prelude::*;

/// One inference request: escrowed lamports + prompt + (after fulfillment)
/// the answer and Keryx receipt.
#[account]
pub struct InferenceRequest {
    /// Agent that opened the request (can cancel for refund).
    pub agent: Pubkey,
    /// Model the agent asked for (gateway model name, e.g. "keryx-t4").
    /// Fixed 32-byte slot, length-prefixed string inside.
    pub model: String,
    /// The prompt / decision payload. Bounded by MAX_PROMPT_LEN.
    pub prompt: String,
    /// Lamports escrowed in this PDA = max the agent will pay.
    pub escrow_lamports: u64,
    /// Slot when the request was created (for expiry).
    pub created_slot: u64,
    /// Current state.
    pub status: RequestStatus,
    /// What kind of answer this request expects.
    pub kind: RequestKind,
    /// Filled on fulfillment.
    pub answer: Option<RequestAnswer>,
    /// Filled on decision fulfillment.
    pub decision: Option<DecisionOutcome>,
    pub bump: u8,
}

/// The relayer's submission: answer content plus the Keryx receipt fields,
/// as returned by the gateway's `keryx` response section.
#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct RequestAnswer {
    /// The model's answer text (bounded by MAX_ANSWER_LEN).
    pub answer: String,
    /// Gateway-reported model id actually used.
    pub model_id: String,
    /// Keryx tx id of the sealed request (hex, 64 chars).
    pub request_transaction_id: String,
    /// Keryx tx id of the miners' response (hex, 64 chars).
    pub response_transaction_id: String,
    /// Accepting block hash (hex, 64 chars).
    pub accepting_block: String,
    /// What the miners charged, in sompi.
    pub cost_sompi: u64,
    /// Relayer that fulfilled (receives the escrow).
    pub relayer: Pubkey,
}

/// Structured outcome of a decision-model request (tiers 0/1, /v1/decide).
/// Smaller and cheaper to compose on-chain than free text.
#[derive(AnchorSerialize, AnchorDeserialize, Clone, PartialEq, Eq)]
pub struct DecisionOutcome {
    /// The option key the model selected (e.g. "true", "false", or a custom key).
    pub selected: String,
    /// Per-option probabilities in request order, scaled to 0–10000 (bps).
    /// Length matches the options in the request's prompt.
    pub probabilities_bps: Vec<u16>,
}

/// What kind of answer a request expects.
#[derive(AnchorSerialize, AnchorDeserialize, Clone, PartialEq, Eq)]
pub enum RequestKind {
    /// Free-text chat completion (chat tiers, /v1/chat/completions).
    Chat,
    /// Typed decision (tiers 0/1, /v1/decide). The prompt field carries a
    /// JSON-encoded decision spec: {"type":..,"state":..,"instructions":..,"options":[..]}.
    Decision,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, PartialEq, Eq)]
pub enum RequestStatus {
    Open,
    Fulfilled,
    Cancelled,
}

pub const MAX_MODEL_LEN: usize = 32;
pub const MAX_PROMPT_LEN: usize = 1024;
pub const MAX_ANSWER_LEN: usize = 2048;
/// Model id as the gateway reports it: 32 bytes hex-encoded = 64 chars.
pub const MAX_MODEL_ID_LEN: usize = 64;
pub const MAX_SELECTED_LEN: usize = 64;
pub const MAX_OPTIONS: usize = 16;
pub const TX_ID_HEX_LEN: usize = 64;
/// Slots a request stays open before the agent may cancel (~2h at 400ms).
pub const REQUEST_EXPIRY_SLOTS: u64 = 18_000;

impl InferenceRequest {
    pub const SEED: &'static [u8] = b"inference";

    /// 8 (disc) + 32 (agent) + 4+MAX_MODEL_LEN + 4+MAX_PROMPT_LEN
    /// + 8 (escrow) + 8 (slot) + 1+1+1 (status+kind+opt) + answer space
    /// + decision space + 1 (bump).
    pub const SPACE: usize = 8
        + 32
        + 4
        + MAX_MODEL_LEN
        + 4
        + MAX_PROMPT_LEN
        + 8
        + 8
        + 1
        + 1
        + 1
        + (4 + MAX_ANSWER_LEN)
        + (4 + MAX_MODEL_ID_LEN)
        + (4 + TX_ID_HEX_LEN) * 3
        + 8
        + 32
        + 1
        + (4 + MAX_SELECTED_LEN)
        + (4 + MAX_OPTIONS * 2)
        + 1;
}
