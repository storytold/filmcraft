set default-list

dev_command := 'cargo run --locked -p filmcraft -- --demo --data-dir "$HOME/Library/Application Support/Botanical Dev"'

# Open the desktop demo with separate development settings and autosaves.
dev:
    {{ dev_command }}

# Rebuild and restart the desktop demo when source files change.
watch:
    watchexec --restart --shell=none -w apps -w crates -w Cargo.toml -w Cargo.lock -- {{ dev_command }}

# Check the desktop app and command-line tool for compile errors.
check:
    cargo check --locked -p filmcraft -p filmcraft-cli

# Format Rust code across the workspace.
fmt:
    cargo fmt --all
