use std::collections::{BTreeMap, HashMap};

use ruff_db::files::File;
use ty_python_core::place::ScopedPlaceId;
use ty_python_core::scope::FileScopeId;

use crate::protocol::{SymbolId, SymbolInfo};

/// A variable: the place a scope of a file binds. Every assignment to `x` in one
/// scope shares it, unlike the salsa id of a `Definition`, which is per assignment
/// and may change between revisions.
///
/// The flag marks an import ty could not follow. It declares nothing where it
/// stands, so references reaching it get a symbol apart from the place's other
/// bindings, one without a defining module.
pub type SymbolKey = (File, FileScopeId, ScopedPlaceId, bool);

/// Gives each variable a session-stable id, and reports each symbol's description
/// only in the first response that mentions it.
#[derive(Default)]
pub struct SymbolRegistry {
    ids: HashMap<SymbolKey, SymbolId>,
    new_symbols: BTreeMap<SymbolId, SymbolInfo>,
}

impl SymbolRegistry {
    pub fn intern(&mut self, key: SymbolKey, describe: impl FnOnce() -> SymbolInfo) -> SymbolId {
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        // Described first, so a panic in `describe` leaves no id without a description.
        let info = describe();
        // Starts at 1, as type ids do, so no id is falsy to a Python client.
        let id = SymbolId::try_from(self.ids.len() + 1).expect("fewer than 2^32 symbols");
        self.ids.insert(key, id);
        self.new_symbols.insert(id, info);
        id
    }

    pub fn drain_new_symbols(&mut self) -> BTreeMap<SymbolId, SymbolInfo> {
        std::mem::take(&mut self.new_symbols)
    }
}
