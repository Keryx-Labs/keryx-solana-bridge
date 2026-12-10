pub mod burn_wrapped;
pub mod initialize;
pub mod mint_wrapped;
pub mod mint_wrapped_nft;

// Anchor's #[program] macro references handler fns via these re-exports;
// the ambiguous-glob warning is inherent to Anchor's instruction pattern.
#[allow(ambiguous_glob_reexports)]
pub use burn_wrapped::*;
#[allow(ambiguous_glob_reexports)]
pub use initialize::*;
#[allow(ambiguous_glob_reexports)]
pub use mint_wrapped::*;
#[allow(ambiguous_glob_reexports)]
pub use mint_wrapped_nft::*;
