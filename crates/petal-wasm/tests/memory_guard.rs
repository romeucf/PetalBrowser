//! Tests the pre-instantiation WebAssembly policy.
use petal_wasm::{MemoryError, MemoryGuard, WASM_PAGE_BYTES};

fn validate(wat: &str, budget: u64) -> Result<(), MemoryError> {
    let wasm = wat::parse_str(wat).expect("valid WAT syntax");
    MemoryGuard::new(budget).validate(&wasm).map(|_| ())
}

#[test]
fn accepts_exact_limit_and_memory_free_modules() {
    assert_eq!(
        validate("(module (memory 0 2))", 2 * WASM_PAGE_BYTES),
        Ok(())
    );
    assert_eq!(validate("(module)", 0), Ok(()));
    assert_eq!(validate("(module (memory 0 0))", 0), Ok(()));
}

#[test]
fn rejects_oversized_maximum_even_when_initial_is_zero() {
    assert_eq!(
        validate("(module (memory 0 2))", 2 * WASM_PAGE_BYTES - 1),
        Err(MemoryError::LimitExceeded {
            maximum_pages: 2,
            allowed_pages: 1
        })
    );
}

#[test]
fn rejects_an_implicit_maximum_and_imported_memory() {
    assert_eq!(
        validate("(module (memory 0))", WASM_PAGE_BYTES),
        Err(MemoryError::MissingMaximum)
    );
    assert_eq!(
        validate(
            r#"(module (import "env" "memory" (memory 0 1)))"#,
            WASM_PAGE_BYTES
        ),
        Err(MemoryError::ImportsUnsupported)
    );
}

#[test]
fn rejects_invalid_memory_limits_and_unsupported_memory_types() {
    for input in [
        "(module (memory 2 1))",
        "(module (memory 0 65537))",
        "(module (memory 0 1) (memory 0 1))",
        "(module (memory i64 0 1))",
        "(module (memory 0 1 shared))",
    ] {
        assert!(
            matches!(validate(input, u64::MAX), Err(MemoryError::InvalidWasm(_))),
            "{input}"
        );
    }
}

#[test]
fn validates_function_bodies_and_rejects_non_wasm_or_implicit_execution() {
    assert!(matches!(
        validate("(module (func (result i32) i64.const 0))", 0),
        Err(MemoryError::InvalidWasm(_))
    ));
    for input in [b"\0aot\x01\0\0\0".as_slice(), b"\0asm\x01\0\0"] {
        assert!(matches!(
            MemoryGuard::default().validate(input),
            Err(MemoryError::InvalidWasm(_))
        ));
    }
    assert_eq!(validate("(component)", 0), Err(MemoryError::NotCoreModule));
    assert_eq!(
        validate("(module (func) (start 0))", 0),
        Err(MemoryError::StartUnsupported)
    );
}

#[test]
fn rejects_wamr_implicit_instantiation_exports() {
    for export in ["__post_instantiate", "__wasm_call_ctors"] {
        let module = format!(r#"(module (func (export "{export}")))"#);
        assert_eq!(validate(&module, 0), Err(MemoryError::InstantiationHook));
    }
}
