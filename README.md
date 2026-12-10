# Keryx ⇄ Solana

Two things live here, both connecting the **Keryx BlockDAG** (Kaspa-derived,
UTXO, 10 BPS, with a proof-of-model AI inference layer) to **Solana**:

1. **Inference oracle** (primary) — Solana programs and agents ask Keryx's AI
   miners a question and get a verifiable answer back on-chain. An agent
   escrows SOL in a request account; a relayer calls the Keryx gateway, and
   the answer + its Keryx receipt (request tx, response tx, accepting block,
   cost) is written back to the request account for any program to read.

2. **Asset bridge** (secondary) — a guardian lock-and-mint bridge for wKERX
   and wrapped NFT inscriptions. Users lock KERX at a bridge address carrying
   a payload; guardians attest M-of-N; an on-chain program verifies the
   signatures and mints.

Keryx has no smart-contract layer, so both sides are driven by off-chain
services against Keryx's payload convention. Each Solana side is a
self-contained Anchor program.

## Layout

```
programs/
  keryx-inference/    Inference oracle: request escrow, fulfill with the
                      Keryx receipt, cancel for refund. (primary)
  keryx-bridge/       Asset bridge: guardian set config, ed25519 attestation
                      verification, wKERX mint/burn, wrapped-NFT mint.
crates/
  keryx-relayer/      The relayer + tools:
    src/lib.rs          guardian bridge core (watcher, aggregation, submit)
    src/bin/inference-relayer.rs
                        inference oracle relayer (gateway → chain)
    src/bin/request-inference.rs
                        open an inference request (chat or decision)
    src/bin/cancel-inference.rs
                        cancel an expired request, refund escrow
    src/bin/bridge-deposit.rs
                        send a wKERX/NFT deposit with payload (the keryx
                        wallet CLI has no --payload flag)
  attestation/        Canonical attestation format + M-of-N signature bundle
                      (asset bridge; wire encoding pinned by golden vectors
                      against programs/keryx-bridge).
relayer.example.yaml  Sample relayer config (testnet-10 ⇄ localnet/devnet).
```

## Inference oracle

A Solana agent opens a request; Keryx answers it; the answer is on Solana.

1. **Request (Solana)** — `create_request` escrows lamports into a request
   PDA with the model and the payload. Two kinds:
   - **Chat** (`keryx-t2`..`t7`): `prompt` is free text → `/v1/chat/completions`.
   - **Decision** (`keryx-t0`/`t1`): `prompt` is a JSON spec
     (`{"type","state","instructions","options"}`) → `/v1/decide`.
2. **Relay (off-chain)** — `inference-relayer` polls for open requests, calls
   the keryx-gateway, and the gateway seals the request to a miner cohort and
   pays KRX from its own wallet.
3. **Answer (Keryx)** — a proof-of-model miner runs the model and posts a
   sealed answer; the Keryx node bonds it to the request on-chain.
4. **Fulfill (Solana)** — the relayer verifies the answer exists on the Keryx
   chain (an AI_RESPONSE tx referencing the request id in the accepting
   block's window), then calls `fulfill_request` / `fulfill_decision`. The
   escrow releases to the relayer; the answer + receipt stay on-chain.
5. **Cancel** — `cancel_request` refunds the escrow if the request goes
   unfulfilled past its expiry (~2h).

### Trust model

The relayer is the receipt verifier: the program enforces value (cost ≤
escrow) and format, not Keryx consensus. Receipt authenticity is vouched for
by the relayer's Keryx-chain check before it submits. A trust-minimized
version (Keryx light-client proofs on Solana) is the endgame, not this
iteration.

### Run the oracle (localnet)

```bash
# 1. Solana local validator
export PATH="$HOME/.local/share/solana/install/active_release/bin:$PATH"
solana-test-validator --reset --quiet --ledger /tmp/bridge-test-ledger &
solana airdrop 10 --url http://127.0.0.1:8899
solana program deploy programs/keryx-inference/target/deploy/keryx_inference.so \
  --program-id programs/keryx-inference/program-keypair.json --url http://127.0.0.1:8899

# 2. The keryx-gateway (from the keryx-gateway repo), serving an inference
#    lineup with at least one provider. Reaches Keryx through the explorer
#    API by default; set KERYX_AGENT_RPC_URL to use a trusted node instead.
KERYX_NETWORK=testnet-10 \
KERYX_AGENT_DATA_DIR=~/keryx-gateway-wallet \
KERYX_GATEWAY_API_KEY=test-key \
KERYX_GATEWAY_MAX_COST_SOMPI=1000000000 \
./keryx-gateway

# 3. relayer.yaml needs a [gateway] section (see relayer.example.yaml):
#    url, api_key, inference_program_id, poll_interval_secs

# 4. Open a decision request (the tiers your GPU can serve):
cargo run -p keryx-relayer --bin request-inference -- \
  --model keryx-t1 --escrow 150000000 \
  --prompt '{"type":"yes_no","state":"<the question>","instructions":"<how to decide>"}'

# 5. Run the relayer:
cargo run -p keryx-relayer --bin inference-relayer
#    --skip-model keryx-t3   # skip tiers with no provider
```

Watch the relayer: `fulfilling request` → `fulfilled <sig>`. Read the outcome
from the request account (`decision.selected` + `decision.probabilities_bps`,
plus the Keryx receipt in `answer`).

> Chat tiers need a model the miner's GPU can prove (tier 3 = 24 GB VRAM).
> Decision tiers 0/1 (Kev-4B, GLiDE-9B) run on 8–12 GB.

### Examples

**Decision** (`keryx-t0`/`keryx-t1`) — a typed yes/no or multiple-choice
answer an on-chain program can act on:

```bash
cargo run -p keryx-relayer --bin request-inference -- \
  --model keryx-t1 --escrow 150000000 \
  --prompt '{"type":"yes_no","state":"A proposal is before the Keryx community: fund the Solana bridge guardian set with 500 KRX from the treasury.","instructions":"Decide whether to fund the bridge."}'
```

The fulfilled account reads:

```text
status: Fulfilled
decision.selected:        "true"          # the model's pick
decision.probabilities:   [3682, 6318]    # [false, true] in basis points
answer.cost_sompi:        130000000       # 1.3 KRX paid to the miner
answer.request_tx:        f6586682...     # sealed request on Keryx
answer.response_tx:       b6714dc6...     # the miner's answer
answer.accepting_block:   153f7be5...     # block that accepted the answer
```

A custom option set (score ranking instead of yes/no) passes `options`:

```bash
--prompt '{"type":"score","state":"...","instructions":"...","options":[{"key":"a","description":"option A"},{"key":"b","description":"option B"}]}'
```

**Chat** (`keryx-t2`..`t7`) — free text, for agents that summarize or draft:

```bash
cargo run -p keryx-relayer --bin request-inference -- \
  --model keryx-t4 --escrow 300000000 \
  --prompt 'Summarize in one sentence why a UTXO BlockDAG reaches finality faster than a linear chain.'
```

The fulfilled account's `answer.answer` holds the model's text. Chat needs a
miner that can prove the tier (see the VRAM table in the keryx-node repo);
decision tiers are the lightest.

> **Reading results from a program:** the request PDA keeps `answer` and
> `decision` after fulfillment. Another Solana program can CPI-read the
> account and branch on `decision.selected` (e.g. release escrowed funds only
> if the model answered `true`).

### Reference

**`request-inference` flags:**

| Flag | Required | Values | Default |
| --- | --- | --- | --- |
| `--model` | yes | `keryx-t0`, `keryx-t1` (decision), `keryx-t2`…`keryx-t7` (chat) | — |
| `--prompt` | yes | chat: free text · decision: JSON spec (below) | — |
| `--escrow` | yes | lamports; must cover the model's cost (tier 1 = 1.3 KRX-equiv = 130000000) | — |
| `--decision` | no | force decision kind (inferred for `keryx-t0`/`t1`) | inferred |
| `--config` | no | path to relayer.yaml | `relayer.yaml` |

**Decision spec** (the `--prompt` JSON for `keryx-t0`/`t1`), matching the
gateway's `/v1/decide`:

| Field | Required | Values |
| --- | --- | --- |
| `type` | yes | `"yes_no"`, `"choice"`, `"score"` |
| `state` | yes | the situation to judge (string) |
| `instructions` | no | how to decide (string) |
| `options` | `choice`/`score` only | `[{"key":"…","description":"…"}]` — 1–255 entries; omitted for `yes_no` (defaults to `[false, true]`) |

Per-kind option rules (enforced by the gateway): `yes_no` takes exactly
`[{"key":"false"},{"key":"true"}]` (omit `options` to get this); `choice`
requires a non-empty `key` per option; `score` requires a non-empty
`description` per option.

**`inference-relayer` flags:**

| Flag | Values | Default |
| --- | --- | --- |
| `--config` | path to relayer.yaml | `relayer.yaml` |
| `--list` | print open requests and exit | off |
| `--skip-model <model>` | repeatable; skip tiers with no provider (e.g. `--skip-model keryx-t3`) | none |

**`cancel-inference`:** `--request <request-pda>` refunds an expired,
unfulfilled request's escrow.

### Using the oracle from an agent

An agent (or any Solana client) drives the whole flow with three calls — open
the request, wait, read the result. No Keryx wallet or miner knowledge needed
on the agent side; the relayer handles Keryx.

**1. Open the request.** Any Solana program or off-chain agent calls
`create_request(model, prompt, escrow_lamports, kind)` on the inference
program. The request PDA is derived from `[b"inference", agent, sha256(model),
sha256(prompt)]`, so the agent can compute its address up front. Fund the
escrow at or above the model's cost.

**2. Wait for fulfillment.** Poll the request account until `status` flips to
`Fulfilled` (the relayer polls every few seconds; a decision lands in roughly
a minute once a miner is serving the tier).

**3. Read the answer.** Deserialize the request account: `decision.selected`
+ `decision.probabilities_bps` for decisions, `answer.answer` for chat, and
the Keryx receipt (`answer.request_transaction_id`, `response_transaction_id`,
`accepting_block`, `cost_sompi`) either way.

**From another Solana program** (the composable case): pass the request PDA as
an account to your program and read it in-handler — no CPI needed for a read:

```rust
// in your program's handler, given the request account:
let request = InferenceRequest::try_deserialize(&mut &request_account.data.borrow()[..])?;
require!(request.status == RequestStatus::Fulfilled, MyError::NotFulfilled);
if let Some(d) = &request.decision {
    require!(d.selected == "true", MyError::Rejected);  // gate on the answer
}
```

The `InferenceRequest`/`RequestStatus`/`DecisionOutcome` types are in
[`programs/keryx-inference/src/state.rs`](programs/keryx-inference/src/state.rs);
add the program as a dependency (or mirror the borsh layout) to deserialize.

## Asset bridge (wKERX / NFT)

1. **Deposit (Keryx)** — user sends KERX to the bridge address with payload
   `keryx-bridge:{"v":1,"op":"deposit","sol":"<solana-pubkey>"}`. NFTs use
   `"op":"nft"` plus `name`/`uri`.
2. **Watch (relayer)** — each guardian watches the bridge address, waits for
   `required_confirmations` virtual-chain depth, and signs a
   `DepositAttestation` (domain-separated, versioned).
3. **Aggregate + submit** — once M-of-N signatures exist, a relayer packs one
   ed25519-verify instruction per guardian signature followed by the program's
   `mint_wrapped` instruction, and submits to Solana.
4. **Verify + mint (on-chain)** — the program reconstructs the canonical
   message, checks each ed25519 instruction against the guardian set and
   threshold, marks the attestation id processed (replay protection), and
   mints wKERX from the config-PDA-owned mint.
5. **Redeem** — `burn_wrapped` burns wKERX and emits a `BurnEvent` with the
   Keryx recipient; guardians sign a multisig payout on Keryx.

## Prerequisites

- Rust toolchain + `cargo`
- Solana CLI (Agave) — `sh -c "$(curl -sSfL https://release.anza.xyz/stable/install)"`
- Anchor 0.30.x — `cargo install --git https://github.com/coral-xyz/anchor avm && avm install 0.30.1 && avm use 0.30.1`
- A keryxd node (from the keryx-node repo)
- For the inference oracle: the keryx-gateway (from the keryx-gateway repo)
  and a synced testnet-10 node with `--utxoindex`

## Build & test

```bash
# Relayer + attestation crates (native)
cargo build
cargo test

# On-chain programs (SBF bytecode)
export PATH="$HOME/.local/share/solana/install/active_release/bin:$HOME/.avm/bin:$PATH"
cd programs/keryx-bridge    && anchor build --no-idl && cd ../..
cd programs/keryx-inference && anchor build --no-idl && cd ../..
```

The golden-vector tests in `crates/attestation/tests/golden_vectors.rs` and
`programs/keryx-bridge/src/verify.rs` assert the *same* byte layout — they are
the contract between the two sides of the asset bridge. Change one, change both.

## Asset-bridge runbook (Keryx testnet-10 ⇄ Solana)

<details>
<summary>Expand for the full wKERX/NFT deployment steps</summary>

### 1. Keryx node (testnet-10)

The relayer talks gRPC (deposit watching) and the deposit tool talks wRPC
Borsh (wallet API), so expose both. If the relayer runs on a different
machine, bind to the LAN, not localhost:

```bash
./target/release/keryxd --testnet --netsuffix=10 \
  --rpclisten=0.0.0.0 \
  --rpclisten-borsh=0.0.0.0 \
  --utxoindex
# Testnet RPC defaults: gRPC :22210, wRPC Borsh :23210, wRPC JSON :24210.
```

Wait for sync. Get test KERX by CPU mining or `rothschild`.

### 2. Guardian keys

```bash
cargo run -p keryx-relayer -- keygen --out guardian-0.key
```

For testnet, one machine can hold several guardian keys (e.g. 2-of-3). For
mainnet each guardian runs independently.

### 3. Deploy the Solana program

```bash
# localnet:
solana program deploy programs/keryx-bridge/target/deploy/keryx_bridge.so \
  --program-id program-keypair.json --url http://127.0.0.1:8899

# devnet (rate-limited):
solana program deploy programs/keryx-bridge/target/deploy/keryx_bridge.so \
  --program-id program-keypair.json \
  --url devnet --max-sign-attempts 2000 --with-compute-unit-price 50000
```

> ⚠️ **The `--program-id` keypair MUST match `declare_id!`.**
> `program-keypair.json` (repo root) is the canonical one
> (`3qsABVeh878TsLiLcixjGHbinv7byFnDsGtHDwsuzYrG`). The keypair under
> `target/deploy/` is different; deploying with it puts the program at an
> address its own code rejects (Anchor `DeclaredProgramIdMismatch`).
> If a deploy dies mid-write, reclaim buffer lamports with
> `solana program close --buffers`.

### 4. Configure the relayer

```bash
cp relayer.example.yaml relayer.yaml
```

Fill in `keryx.rpc_address`, `keryx.bridge_address`, `solana.rpc_url`,
`solana.fee_payer_keypair`, and the `guardian` block. `relayer.yaml`, `*.key`
and the state file are gitignored — never commit them.

### 5. Initialize the bridge

```bash
cargo run -p keryx-relayer -- init-bridge   # config PDA + wKERX mint
```

### 6. Verify without a Keryx deposit

```bash
cargo run -p keryx-relayer -- check-node
cargo run -p keryx-relayer -- dev-mint --amount 100000000
```

### 7. Run the relayer

```bash
cargo run -p keryx-relayer -- run
```

The loop is fully wired: gRPC watcher → attestation → M-of-N aggregation →
Solana submit, with processed attestation ids persisted to `state_file`.
`--dry-run` runs fully offline. Peer guardian signatures enter via
`Bridge::add_guardian_signature` (the future P2P swarm seam).

> The watcher starts at the current chain sink — **send deposits only while
> the relayer is running**; deposits made while it is down are not backfilled.

### 8. Send a deposit

```bash
cargo run -p keryx-relayer --bin bridge-deposit -- \
  --sol <your-solana-address-base58> --amount 100000000
```

Watch the relayer log: `deposit confirmed` → `attested deposit` →
`minted wKERX <solana-sig>`.

</details>

## Status / roadmap

**Inference oracle (primary)**
- [x] Request program: escrow, fulfill (chat + decision), cancel-refund
- [x] Inference relayer: gateway call, on-chain receipt verification, fulfill
- [x] End-to-end on localnet: escrow → gateway → miner → answer on-chain
- [ ] Decision/chat fulfillment for the full H18 lineup (chat tiers need
      larger GPUs than the current test rig)
- [ ] Relay-path (KERYX_API_URL) support in addition to node/explorer
- [ ] Solana-side composition helpers (read a fulfilled decision from a CPI)

**Asset bridge (secondary)**
- [x] Attestation format + M-of-N signature verification (both sides, tested)
- [x] wKERX mint/burn Anchor program (SBF-built)
- [x] Relayer core loop: config, guardian signer, aggregation, replay store
- [x] Production Keryx watcher (gRPC block-scanning `GrpcWatcher`)
- [x] Production Solana submitter (ed25519 introspection; verified `dev-mint`)
- [x] `bridge-deposit` tool (wallet send with payload over wRPC)
- [ ] Guardian peer-to-peer signature aggregation (threshold > 1)
- [ ] Keryx multisig payout coordinator (redemptions)
- [ ] NFT lane in the relayer loop (on-chain `mint_wrapped_nft` exists)
- [ ] Metaplex metadata CPI for wrapped NFTs (currently plain supply-1 mint)
- [ ] Accepted-transaction coverage for red blocks (watcher scans selected
      chain only; revisit before mainnet)
- [ ] IDL generation (`anchor build` — blocked by an anchor-syn/proc-macro2
      issue under the SBF toolchain; use `--no-idl`)

## Security notes

- **Domain separation**: attestations are prefixed with a 32-byte domain tag
  and a protocol version, so guardian signatures can't be replayed as any
  other kind of signature or across bridge versions.
- **Replay protection**: each attestation id gets a PDA; a second mint with
  the same id fails account-init.
- **Finality**: Keryx confirmations are probabilistic (GHOSTDAG). The default
  `required_confirmations: 20` (~2s at 10 BPS) is a testnet starting point —
  raise it for real value.
- **Guardian set**: the asset bridge's security is exactly the guardian
  multisig. The design is migration-friendly: the guardian check can later be
  replaced by covenant scripts or a rollup contract without breaking users.
- **Oracle**: the inference relayer is trusted to verify receipts. The escrow
  only releases against a cost the agent pre-authorized, and an unfulfilled
  request is refundable after expiry — the worst case is a delayed answer,
  not lost funds.
