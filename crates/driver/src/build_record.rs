//! The no-op fast path for native builds:
//! when nothing that goes into a build
//! has changed since the last build of the same output, and the output is
//! still the file that build wrote, `rain build` and `rain run --release`
//! keep it instead of checking and generating code again.
//!
//! What goes into a build: every loaded file's name and text (`rain.yml`
//! files included), the project's structure (drops, requires, capabilities),
//! the compiler, the kind of output and the code generation options (target,
//! sanitizer, C compiler, ABI version; see [`native::key`]). A build that
//! reported anything, warnings included, isn't recorded, so the fast path
//! never hides a diagnostic a full build would show.
//!
//! One record per output, `builds/<hash of the output's path>.json` in the
//! cache directory.

use crate::drop::Project;
use crate::native;
use rain_codegen_llvm as codegen;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Bump when what a record holds, or what counts as an input, changes.
const VERSION: u64 = 2;

/// A unit as a build's `--format=json` report lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub name: String,
    pub drop: String,
    pub from_library: bool,
}

/// The record for building `output`, and the key of today's inputs.
pub struct BuildRecord {
    file: PathBuf,
    inputs: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl BuildRecord {
    /// The record for building `project` into `output` as `kind` (`program`,
    /// `wasm`, `run`) with `opts`. `None` when the fast path can't apply:
    /// the project already has diagnostics (from loading), or the IR is
    /// being dumped for debugging.
    pub fn new(
        project: &Project,
        output: &Path,
        kind: &str,
        opts: &codegen::Options,
    ) -> Option<BuildRecord> {
        if !project.diagnostics.is_empty() || std::env::var_os("RAIN_DUMP_IR").is_some() {
            return None;
        }
        // The linker too: lld (once installed) links a different binary.
        let mut content = format!(
            "{kind}\0{}\0{}\0{}\0",
            crate::check_cache::compiler_id(),
            crate::check_cache::project_print(project),
            native::lld_flag().unwrap_or("")
        );
        // And the Windows toolchain, whose libraries go in the program.
        if opts
            .triple
            .as_deref()
            .is_some_and(|t| t.contains("-windows-"))
        {
            content.push_str(&native::windows_cc(opts).unwrap_or_default());
            content.push('\0');
        }
        // The test-only switch that keeps proven checks changes the code, as
        // in units' keys (unit_keys.rs): without this, a build with it took
        // the binary the last build without it left.
        if codegen::keep_checks() {
            content.push_str("keep checks\0");
        }
        for f in project.map.files() {
            content.push_str(&format!("{}\0{}\0{}\0", f.name, f.text.len(), f.text));
        }
        // Embedded files are inputs too (SPEC §11): what each call matched,
        // and each file's contents.
        for d in &project.drops {
            for f in &d.files {
                for call in &f.embeds {
                    content.push_str(&format!("embed {}\0{}\0", call.pattern, call.text));
                    for x in &call.files {
                        content.push_str(&format!(
                            "{}\0{}\0{}\0",
                            x.id,
                            x.key,
                            hex(&Sha256::digest(&x.bytes))
                        ));
                    }
                }
            }
        }
        let inputs = native::key("build-inputs", &content, opts);
        let abs = std::path::absolute(output).unwrap_or_else(|_| output.to_path_buf());
        let name = native::key("build-output", &abs.to_string_lossy(), opts);
        let file = native::cache_dir()
            .join("builds")
            .join(format!("{name}.json"));
        Some(BuildRecord { file, inputs })
    }

    /// The units of the last build, if it had exactly today's inputs and
    /// `output` is still the file it wrote.
    pub fn unchanged(&self, output: &Path) -> Option<Vec<Unit>> {
        let text = std::fs::read_to_string(&self.file).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        if v["version"] != VERSION || v["inputs"] != self.inputs.as_str() {
            return None;
        }
        if v["output"].as_str()? != native::file_hash(output)? {
            return None;
        }
        crate::cache::used(&self.file);
        v["units"]
            .as_array()?
            .iter()
            .map(|u| {
                Some(Unit {
                    name: u["name"].as_str()?.to_string(),
                    drop: u["drop"].as_str()?.to_string(),
                    from_library: u["from_library"].as_bool()?,
                })
            })
            .collect()
    }

    /// Records a build that reported nothing and left a binary hashing to
    /// `output_hash` (from [`native::Report`], hashed before the rename, so
    /// a concurrent build of the same path can't pair these inputs with its
    /// binary). Failing to write it only costs the next build its fast path.
    pub fn save(&self, output_hash: Option<&str>, units: &[Unit]) {
        let Some(out) = output_hash else {
            self.forget();
            return;
        };
        let units: Vec<Value> = units
            .iter()
            .map(|u| json!({"name": u.name, "drop": u.drop, "from_library": u.from_library}))
            .collect();
        let v = json!({
            "version": VERSION,
            "inputs": self.inputs,
            "output": out,
            "units": units,
        });
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self
            .file
            .with_extension(format!("tmp{}", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_string(&v).expect("json")).is_ok() {
            let _ = std::fs::rename(&tmp, &self.file);
        }
    }

    /// Forgets the record (a build that failed or reported something).
    pub fn forget(&self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Finding 21 of the security review: the record names the binary this
    /// build linked (hashed in staging), so a binary another build renamed
    /// over the output afterwards doesn't take this build's fast path.
    #[test]
    fn record_names_the_binary_this_build_linked() {
        let dir = std::env::temp_dir().join(format!("rain-record-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let output = dir.join("app");
        let record = BuildRecord {
            file: dir.join("record.json"),
            inputs: "inputs".to_string(),
        };
        let units = [Unit {
            name: "main".to_string(),
            drop: "app".to_string(),
            from_library: false,
        }];
        // This build linked "ours"; another renamed "theirs" over it before
        // the record was saved.
        std::fs::write(&output, "ours").unwrap();
        let ours = native::file_hash(&output);
        std::fs::write(&output, "theirs").unwrap();
        record.save(ours.as_deref(), &units);
        assert_eq!(record.unchanged(&output), None);
        std::fs::write(&output, "ours").unwrap();
        assert_eq!(record.unchanged(&output), Some(units.to_vec()));
        // No hash (the binary couldn't be read): no record at all.
        record.save(None, &units);
        assert_eq!(record.unchanged(&output), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
