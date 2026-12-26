use nexus_c::compile;

fn elf_u64(elf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(elf[off..off + 8].try_into().unwrap())
}

#[test]
fn emits_elf_header() {
    let elf = compile("int main() { return 0; }").expect("compile fails");
    assert_eq!(&elf[0..4], b"\x7fELF");
    assert_eq!(elf_u64(&elf, 24), 0x40_0078); // entry point: base + headers
}

#[test]
fn has_loadable_segment() {
    let elf = compile("int main() { return 0; }").expect("compile fails");
    let phoff = 64;
    let p_type = u32::from_le_bytes(elf[phoff..phoff + 4].try_into().unwrap());
    assert_eq!(p_type, 1); // PT_LOAD
    let p_vaddr = elf_u64(&elf, phoff + 16);
    assert_eq!(p_vaddr, 0x40_0000);
}

#[test]
fn simple_program_compiles() {
    let src = "int main() {\n    int a = 2 + 3 * 4;\n    return a;\n}\n";
    let elf = compile(src).expect("compile fails: {src}");
    assert!(elf.len() > 64 + 56);
}

#[test]
fn printf_program_compiles() {
    let src = r#"int main() {
    printf("sum = %d\n", 7);
    return 0;
}
"#;
    let elf = compile(src).expect("compile fails");
    assert_eq!(&elf[0..4], b"\x7fELF");
}

#[test]
fn compile_errors_on_bad_input() {
    let result = compile("this is not c");
    assert!(result.is_err());
}
