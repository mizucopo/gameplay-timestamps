"""Require and execute the product's credential contract, including ignored tests."""
import subprocess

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
    "credential_retirement::tests::retirement_three_calendar_months_clamp_to_month_end",
    "credential_retirement::tests::retirement_before_due_or_unknown_never_accesses_store",
    "credential_retirement::tests::retirement_duplicate_ids_never_trigger_deletion",
    "credential_retirement::tests::retirement_at_due_deletes_only_explicit_id_and_retries_safely",
}


def main():
    listed = subprocess.run([*COMMAND, "--", "--list"], check=True, capture_output=True, text=True)
    tests = {line.removesuffix(": test") for line in listed.stdout.splitlines() if line.endswith(": test")}
    missing = REQUIRED - tests
    if missing:
        raise SystemExit("Missing credential contract tests: " + ", ".join(sorted(missing)))
    subprocess.run([*COMMAND, "--", "--include-ignored"], check=True)


if __name__ == "__main__":
    main()
