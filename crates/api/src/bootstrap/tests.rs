use infrastructure::{
    InMemoryAuditLogRepository, InMemoryUserRepository, PasswordService, verify_audit_chain,
};

use super::*;

#[test]
fn parse_bootstrap_args_handles_defaults_flags_help_and_rejects_plaintext_password() {
    let help = parse_bootstrap_args(["--help"]).unwrap();
    assert!(matches!(help, BootstrapCliAction::Help(_)));

    let default_args = parse_bootstrap_args(["--email", "ops@example.com"]).unwrap();
    assert_eq!(
        default_args,
        BootstrapCliAction::Run(BootstrapCliArgs {
            email: Some("ops@example.com".to_owned()),
            role: UserRole::Admin,
            password_source: PasswordSource::EnvVar("BOOTSTRAP_ADMIN_PASSWORD".to_owned()),
            update_existing: false,
        })
    );

    let full_args = parse_bootstrap_args([
        "--email",
        "finance@example.com",
        "--role",
        "FINANCE_APPROVER",
        "--password-stdin",
        "--update-existing",
    ])
    .unwrap();
    assert_eq!(
        full_args,
        BootstrapCliAction::Run(BootstrapCliArgs {
            email: Some("finance@example.com".to_owned()),
            role: UserRole::FinanceApprover,
            password_source: PasswordSource::Stdin,
            update_existing: true,
        })
    );

    assert!(parse_bootstrap_args(["--email", "a@b.com", "--password", "secret123456"]).is_err());
    assert!(parse_bootstrap_args(["--password-stdin", "--password-env", "MY_PASS"]).is_err());
    assert!(parse_bootstrap_args(["--role", "SUPERUSER"]).is_err());
}

#[tokio::test]
async fn bootstrap_user_is_idempotent_supports_update_existing_and_preserves_audit_chain() {
    let users = InMemoryUserRepository::new();
    let audit_logs = InMemoryAuditLogRepository::new();

    // First run creates user
    let first = bootstrap_user_with_repos(
        &users,
        &audit_logs,
        BootstrapUserRequest {
            email: "  Root@Example.com ".to_owned(),
            password: SecretString::from("InitialPass123!".to_owned()),
            role: UserRole::Admin,
            update_existing: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(first.action_label(), "created");
    let user_id = first.user().id;
    assert_eq!(first.user().email, "root@example.com");

    // Second run without --update-existing is a no-op
    let second = bootstrap_user_with_repos(
        &users,
        &audit_logs,
        BootstrapUserRequest {
            email: "root@example.com".to_owned(),
            password: SecretString::from("DifferentPass123!".to_owned()),
            role: UserRole::Auditor,
            update_existing: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(second.action_label(), "already_exists");
    assert_eq!(second.user().id, user_id);
    assert_eq!(second.user().role, UserRole::Admin);
    assert!(
        PasswordService::verify_password(
            &SecretString::from("InitialPass123!".to_owned()),
            &second.user().password_hash
        )
        .unwrap()
    );

    // Update run with --update-existing updates password, role, and reactivates
    let third = bootstrap_user_with_repos(
        &users,
        &audit_logs,
        BootstrapUserRequest {
            email: "root@example.com".to_owned(),
            password: SecretString::from("RotatedPass456!".to_owned()),
            role: UserRole::Admin,
            update_existing: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(third.action_label(), "updated");
    assert!(
        PasswordService::verify_password(
            &SecretString::from("RotatedPass456!".to_owned()),
            &third.user().password_hash
        )
        .unwrap()
    );

    let entries = audit_logs.list_all_ordered(50).await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].action, "USER_BOOTSTRAPPED");
    assert_eq!(entries[1].action, "USER_BOOTSTRAPPED_UPDATED");
    verify_audit_chain(&entries).unwrap();
    for entry in &entries {
        let serialized = serde_json::to_string(&entry.payload_json).unwrap();
        assert!(!serialized.contains("InitialPass123!"));
        assert!(!serialized.contains("RotatedPass456!"));
    }
}
