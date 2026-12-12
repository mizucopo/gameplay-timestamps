"""Require and execute the product's credential contract, including ignored tests."""
import subprocess  # nosec B404

# Run the fixed Cargo test command on the runner without a shell.
COMMAND = ["cargo", "test", "--manifest-path", "src-tauri/Cargo.toml", "--test", "credential_store_contract"]
REQUIRED = {
    "platform_storage_layout_and_restore",
    "application_and_storage_areas_remain_separate",
    "individual_update_and_explicit_delete",
    "unapproved_legacy_store_is_untouched",
    "concurrent_new_versions_preserve_both_updates",
    "hidden_or_disabled_fields_are_preserved",
    "unavailable_store_preserves_values",
    "windows_oversize_preserves_existing_values",
}


def main():
    listed = subprocess.run([*COMMAND, "--", "--list"], check=True, capture_output=True, text=True)  # nosec B603
    tests = {line.removesuffix(": test") for line in listed.stdout.splitlines() if line.endswith(": test")}
    missing = REQUIRED - tests
    if missing:
        raise SystemExit("Missing credential contract tests: " + ", ".join(sorted(missing)))
    subprocess.run([*COMMAND, "--", "--include-ignored"], check=True)  # nosec B603


if __name__ == "__main__":
    main()
