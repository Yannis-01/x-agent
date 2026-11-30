import unittest
from scripts.check_cordis_layers import violates_layer


class LayerTests(unittest.TestCase):
    def test_nested_loader_can_import_its_own_layer_but_not_the_sdk(self):
        self.assertFalse(violates_layer('use crate::loader::LiveLoader; pub(in crate::loader) enum Prepared {}', 'loader'))
        self.assertTrue(violates_layer('use crate::{loader::LiveLoader, sdk::FunctionPlugin};', 'loader'))

    def test_native_core_still_rejects_optional_layer_imports(self):
        self.assertTrue(violates_layer('use crate::loader::LiveLoader;', 'event'))
        self.assertTrue(violates_layer('use crate::{timer::Timer, Event};', 'resources'))
        self.assertFalse(violates_layer('// use crate::loader::LiveLoader;\nuse crate::Context;', 'event'))
