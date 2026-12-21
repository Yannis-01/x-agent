#[test]
fn refine_instructions_re_exports_contract_constant() {
    assert_eq!(
        codeagent_plugin_memory_management::memory_experience::REFINE_INSTRUCTIONS,
        context_management_contracts::memory::REFINE_INSTRUCTIONS
    );
}
