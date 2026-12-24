//! Random edits over a small tree whose names, paths, and configurations
//! collide on purpose. Every operation is valid in any state, so any
//! subsequence of an edit sequence is an edit sequence too.
use super::Tree;
use super::edit_templates::{NAMES, flood, template};
use super::edit_upkeep;
use std::fmt;

/// Files a sequence may touch; sibling names straddle `/` so component order
/// and byte order of paths disagree.
const PATHS: [&str; 30] = [
    "src/a.rs",
    "src/a/deep.rs",
    "src/b.rs",
    "src-gen/a.rs",
    "web/a.ts",
    "web/a/index.ts",
    "web/b.js",
    "web/lib/a.ts",
    "a.ts",
    "lua/a.luau",
    "lua/a/init.luau",
    "lua/b.luau",
    "dm/world.dme",
    "dm/a.dm",
    "cs/A.cs",
    "php/Base.php",
    "php/Child.php",
    "src/XF.php",
    "src/addons/Foo/Widget.php",
    "src/addons/Foo/addon.json",
    "src/addons/Foo/_data/class_extensions.xml",
    "src/addons/Bar/addon.json",
    "notes.txt",
    "tsconfig.json",
    "web/tsconfig.json",
    "web/jsconfig.json",
    ".luaurc",
    "lua/.luaurc",
    "trufflepig.json",
    "default.project.json",
];
const IGNORE_FILE: &str = ".ignore";
const VARIANTS: u8 = 8;

/// An index into [`PATHS`], printed as its path.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PathSlot(u8);

impl fmt::Debug for PathSlot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}", self.path())
    }
}

impl PathSlot {
    pub(super) fn of(path: &str) -> Self {
        let slot = PATHS.iter().position(|known| *known == path);
        Self(slot.expect("a path of the tree") as u8)
    }

    fn path(self) -> &'static str {
        PATHS[usize::from(self.0)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Edit {
    /// Replaces the file with its template for this variant.
    Write {
        slot: PathSlot,
        variant: u8,
    },
    Delete(PathSlot),
    Rename {
        from: PathSlot,
        to: PathSlot,
    },
    CopyBytes {
        from: PathSlot,
        to: PathSlot,
    },
    Swap {
        first: PathSlot,
        second: PathSlot,
    },
    /// Moves every span without changing a name.
    ShiftSpans(PathSlot),
    Binary(PathSlot),
    Touch(PathSlot),
    /// Defines one name more often than a candidate list keeps.
    Flood {
        slot: PathSlot,
        name: u8,
    },
    /// Ignores one path, or none when it already is.
    ToggleIgnore(PathSlot),
    /// Leaves the facts an older extractor would have published.
    AgeExtraction,
    /// Runs a slice that ends after retaining this many extractions.
    Interrupt(u8),
    /// Damages stored rows of the file and reports it, as a query does.
    Damage {
        slot: PathSlot,
        facts: bool,
    },
    /// Ends a batch: index incrementally and compare with a rebuild.
    Publish,
}

/// Every file in the variant that fits the others.
pub(super) fn fitting_tree() -> Vec<Edit> {
    (0..PATHS.len() as u8)
        .map(|slot| Edit::Write {
            slot: PathSlot(slot),
            variant: 0,
        })
        .collect()
}

/// SplitMix64: a seed names one sequence on every platform.
pub(super) struct EditGenerator(u64);

impl EditGenerator {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((mixed ^ (mixed >> 31)) % bound as u64) as usize
    }

    fn slot(&mut self) -> PathSlot {
        PathSlot(self.next(PATHS.len()) as u8)
    }

    /// Half the time the variant whose files fit together.
    fn variant(&mut self) -> u8 {
        if self.next(2) == 0 {
            0
        } else {
            self.next(usize::from(VARIANTS)) as u8
        }
    }

    fn edit(&mut self) -> Edit {
        match self.next(28) {
            0..=8 => Edit::Write {
                slot: self.slot(),
                variant: self.variant(),
            },
            9..=10 => Edit::Delete(self.slot()),
            11..=12 => Edit::Rename {
                from: self.slot(),
                to: self.slot(),
            },
            13 => Edit::CopyBytes {
                from: self.slot(),
                to: self.slot(),
            },
            14 => Edit::Swap {
                first: self.slot(),
                second: self.slot(),
            },
            15..=16 => Edit::ShiftSpans(self.slot()),
            17 => Edit::Binary(self.slot()),
            18 => Edit::Touch(self.slot()),
            19 => Edit::Flood {
                slot: self.slot(),
                name: self.next(NAMES.len()) as u8,
            },
            20 => Edit::ToggleIgnore(self.slot()),
            21 => Edit::AgeExtraction,
            22 => Edit::Interrupt(self.next(6) as u8),
            23..=24 => Edit::Damage {
                slot: self.slot(),
                facts: self.next(2) == 0,
            },
            _ => Edit::Publish,
        }
    }

    /// Writes a random half of the tree, publishes it, then makes `edits` edits.
    pub(super) fn sequence(&mut self, edits: usize) -> Vec<Edit> {
        let mut sequence = Vec::with_capacity(PATHS.len() + edits + 1);
        for slot in 0..PATHS.len() as u8 {
            if self.next(4) > 0 {
                sequence.push(Edit::Write {
                    slot: PathSlot(slot),
                    variant: self.variant(),
                });
            }
        }
        sequence.push(Edit::Publish);
        sequence.extend((0..edits).map(|_| self.edit()));
        sequence
    }
}

/// Applies one edit; an edit of a missing file does nothing.
pub(super) fn apply(tree: &mut Tree, edit: Edit) {
    match edit {
        Edit::Write { slot, variant } => {
            tree.write(slot.path(), template(slot.path(), variant));
        }
        Edit::Delete(slot) => {
            if tree.read(slot.path()).is_some() {
                tree.remove(slot.path());
            }
        }
        Edit::Rename { from, to } => {
            if from != to && tree.read(from.path()).is_some() {
                tree.rename(from.path(), to.path());
            }
        }
        Edit::CopyBytes { from, to } => {
            if let Some(bytes) = tree.read(from.path()) {
                tree.write(to.path(), &bytes);
            }
        }
        Edit::Swap { first, second } => {
            if let (Some(one), Some(two)) = (tree.read(first.path()), tree.read(second.path())) {
                tree.write(first.path(), &two);
                tree.write(second.path(), &one);
            }
        }
        Edit::ShiftSpans(slot) => {
            if let Some(bytes) = tree.read(slot.path()) {
                let shifted: Vec<u8> = b"\n\n".iter().chain(&bytes).copied().collect();
                tree.write(slot.path(), &shifted);
            }
        }
        Edit::Binary(slot) => tree.write(slot.path(), b"binary\0bytes"),
        Edit::Touch(slot) => {
            if let Some(bytes) = tree.read(slot.path()) {
                tree.write(slot.path(), &bytes);
            }
        }
        Edit::Flood { slot, name } => {
            tree.write(slot.path(), flood(slot.path(), NAMES[usize::from(name)]));
        }
        Edit::ToggleIgnore(slot) => {
            let line = format!("{}\n", slot.path());
            let ignored = tree.read(IGNORE_FILE).unwrap_or_default();
            let next = if ignored == line.as_bytes() {
                ""
            } else {
                &line
            };
            tree.write(IGNORE_FILE, next.as_bytes());
        }
        Edit::AgeExtraction => edit_upkeep::age_extraction(tree),
        Edit::Interrupt(files) => edit_upkeep::interrupted_slice(tree, usize::from(files)),
        Edit::Damage { slot, facts } => edit_upkeep::damage(tree, slot.path(), facts),
        Edit::Publish => {}
    }
}

/// A smaller edit with the same shape, for shrinking.
pub(super) fn simpler(edit: Edit) -> Option<Edit> {
    match edit {
        Edit::Write { slot, variant } if variant > 0 => Some(Edit::Write { slot, variant: 0 }),
        Edit::Swap { first, second }
        | Edit::Rename {
            from: first,
            to: second,
        } => Some(Edit::CopyBytes {
            from: first,
            to: second,
        }),
        Edit::Flood { slot, .. } => Some(Edit::Write { slot, variant: 0 }),
        _ => None,
    }
}
