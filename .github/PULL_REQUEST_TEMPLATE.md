## Summary

<!-- What changed and why? Keep it short and concrete. -->

## Related issues

<!-- Closes #123, Refs #456 -->

## Validation

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings`
- [ ] `cargo test --workspace --locked`
- [ ] `cargo audit`
- [ ] Relevant `scripts/e2e*.sh` checks added or updated
- [ ] README / docs / CHANGELOG updated if behavior or release notes changed

## Security and compatibility

- [ ] No secrets, client assets, exported data, databases, or private keys added
- [ ] Schema migration and backward compatibility considered
- [ ] Protocol changes include bot/E2E coverage
- [ ] World-loop changes avoid blocking or unbounded work

## Agent notes

<!-- If an agent opened this PR, list commands run and any checks not run. -->
