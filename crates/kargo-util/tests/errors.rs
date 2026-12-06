//! `KargoError` display text, and the exit code each variant maps to.

use kargo_util::errors::{KargoError, EXIT_NETWORK, EXIT_RESOLUTION, EXIT_USAGE};

#[test]
fn io_error_display() {
    let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "file missing");
    let err = KargoError::from(io_err);
    assert!(err.to_string().contains("I/O error"), "got: {err}");
}

#[test]
fn manifest_error_display() {
    let err = KargoError::Manifest {
        message: "bad syntax".to_string(),
    };
    assert_eq!(err.to_string(), "Manifest error: bad syntax");
}

#[test]
fn resolution_error_display() {
    let err = KargoError::Resolution {
        message: "conflict".to_string(),
    };
    assert_eq!(err.to_string(), "Dependency resolution failed: conflict");
}

#[test]
fn compilation_error_display() {
    let err = KargoError::Compilation {
        message: "kotlinc failed".to_string(),
    };
    assert_eq!(err.to_string(), "Compilation failed: kotlinc failed");
}

#[test]
fn network_error_display() {
    let err = KargoError::Network {
        message: "timeout".to_string(),
    };
    assert_eq!(err.to_string(), "Network error: timeout");
}

#[test]
fn toolchain_error_display() {
    let err = KargoError::Toolchain {
        message: "not found".to_string(),
    };
    assert_eq!(err.to_string(), "Toolchain error: not found");
}

#[test]
fn generic_error_display() {
    let err = KargoError::Generic {
        message: "something broke".to_string(),
    };
    assert_eq!(err.to_string(), "something broke");
}

#[test]
fn io_error_from_conversion() {
    let io_err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
    let kargo_err: KargoError = io_err.into();
    matches!(kargo_err, KargoError::Io(_));
}

#[test]
fn self_update_integrity_error_display() {
    let err = KargoError::SelfUpdateIntegrity {
        message: "kargo-x86_64-apple-darwin.tar.gz does not match".to_string(),
    };
    assert_eq!(err.to_string(), "kargo-x86_64-apple-darwin.tar.gz does not match");
}

#[test]
fn self_update_integrity_exits_with_the_network_code() {
    let err = KargoError::SelfUpdateIntegrity {
        message: "unverifiable".to_string(),
    };
    assert_eq!(
        err.exit_code(),
        EXIT_NETWORK,
        "exit codes are a documented interface; an unverifiable download is a          repository failure, as a checksum mismatch already is"
    );
}

#[test]
fn managed_install_names_the_manager_and_the_command() {
    let err = KargoError::ManagedInstall {
        manager: "Homebrew".to_string(),
        update: "brew upgrade kargo".to_string(),
    };

    assert_eq!(
        err.to_string(),
        "Kargo was installed with Homebrew, which manages this binary"
    );
    let help = miette::Diagnostic::help(&err)
        .map(|help| help.to_string())
        .unwrap_or_default();
    assert!(
        help.contains("brew upgrade kargo") && help.contains("--force"),
        "a refusal has to name the command that works and the way past it: {help}"
    );
}

#[test]
fn managed_install_exits_with_the_usage_code() {
    let err = KargoError::ManagedInstall {
        manager: "npm".to_string(),
        update: "npm i -g @kargobuild/kargo@latest".to_string(),
    };

    assert_eq!(
        err.exit_code(),
        EXIT_USAGE,
        "exit codes are a documented interface; nothing is wrong with the machine, \
         the command itself is the wrong one to run here"
    );
}

#[test]
fn no_variant_names_the_coordinate_the_target_and_the_variants() {
    let err = KargoError::NoVariant {
        coordinate: "com.example:lib:1.0.0".to_string(),
        target: "ios-arm64".to_string(),
        available: "jvmApiElements, jvmRuntimeElements".to_string(),
    };

    assert_eq!(
        err.to_string(),
        "com.example:lib:1.0.0 publishes no variant for target ios-arm64"
    );
    assert_eq!(
        err.exit_code(),
        EXIT_RESOLUTION,
        "a dependency that cannot be consumed is a resolution failure, whatever named it"
    );
}
