//! Ports of the ExecC slice of Go tests: `internal/proxy` (package files), `internal/proxy/oauth`
//! and the `internal/proxy/executor` files named `p*`..`z*`. Every test carries a
//! `// go: <file>::<Test>` marker for `scripts/go_test_inventory.py`.

mod proxy_core;
mod responses_build;
mod support;
