pub mod diagrams;
pub mod markdown;

use fabric_model::FabricTopology;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum DocsError {
    #[error("failed writing documentation file {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

#[derive(Debug, Clone)]
pub struct GeneratedDocs {
    pub mermaid: String,
    pub dot: String,
    pub as_built_markdown: String,
}

/// Compiles Mermaid, Graphviz DOT, and As-Built Markdown artifacts from a `FabricTopology` IR.
pub fn generate_all_docs(topo: &FabricTopology) -> GeneratedDocs {
    let mermaid = diagrams::render_mermaid(topo);
    let dot = diagrams::render_graphviz_dot(topo);
    let as_built_markdown = markdown::render_as_built_markdown(topo, &mermaid);
    GeneratedDocs {
        mermaid,
        dot,
        as_built_markdown,
    }
}

/// Writes `topology.mmd`, `topology.dot`, and `AS_BUILT.md` into `out_dir`.
pub fn write_docs(docs: &GeneratedDocs, out_dir: impl AsRef<Path>) -> Result<Vec<PathBuf>, DocsError> {
    let dir = out_dir.as_ref();
    fs::create_dir_all(dir).map_err(|source| DocsError::Io {
        path: dir.to_path_buf(),
        source,
    })?;

    let files = [
        ("topology.mmd", &docs.mermaid),
        ("topology.dot", &docs.dot),
        ("AS_BUILT.md", &docs.as_built_markdown),
    ];

    let mut written = Vec::new();
    for (name, content) in files {
        let path = dir.join(name);
        fs::write(&path, content).map_err(|source| DocsError::Io {
            path: path.clone(),
            source,
        })?;
        written.push(path);
    }
    Ok(written)
}
