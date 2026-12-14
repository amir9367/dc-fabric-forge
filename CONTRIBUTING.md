# Contributing to `dc-fabric-forge`

## Development Principles

1. **Strict Source-of-Truth Separation**: `fabric-forge render` must only read from the NetBox 4.x REST API, never from local `intent/*.yaml` files.
2. **Pre-Render Invariants**: Any new fabric feature (VRF, VLAN, BFD, LLDP, Route Target) must include structural validation in `crates/fabric-model/src/validate.rs`.
3. **Deterministic Rendering**: Templates in `templates/` use MiniJinja strict undefined mode and LF line endings so `fabric-forge diff` produces reproducible SHA-256 manifests.
4. **Offline + Live Verification**: Add unit or `wiremock` integration tests for all new crates/modules, and verify live behavior through `.github/workflows/ci.yml`.

## Running Checks

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Commit Style

Use Conventional Commits:
- `feat(<crate>): ...` for new capabilities
- `fix(<crate>): ...` for bug fixes
- `refactor(<crate>): ...` for internal restructuring
- `test(<crate>): ...` for added test coverage
- `docs: ...` / `ci: ...` / `chore: ...` for documentation, workflows, and repo tooling
