use std::io;
use std::path::{Path, PathBuf};

/// Marian GEMM precision encoded by the model asset name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GemmPrecision {
    /// A model shipped as `*.intgemm.alphas.bin`.
    Int8ShiftAlphaAll,
    /// A legacy model shipped as `*.intgemm8.bin`.
    Int8ShiftAll,
}

impl GemmPrecision {
    /// Literal accepted by Marian's `gemm-precision` option.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Int8ShiftAlphaAll => "int8shiftAlphaAll",
            Self::Int8ShiftAll => "int8shiftAll",
        }
    }
}

/// Uncompressed assets for a single direction from the Mozilla model registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLayout {
    /// Quantized model.
    pub model: PathBuf,
    /// Source vocabulary.
    pub source_vocabulary: PathBuf,
    /// Target vocabulary, which can equal the source vocabulary.
    pub target_vocabulary: PathBuf,
    /// Binary lexical shortlist.
    pub shortlist: PathBuf,
    /// Precision required by the model file.
    pub precision: GemmPrecision,
}

impl ModelLayout {
    /// Add the resolved model paths and precision as utility arguments.
    ///
    /// The command may start a browser-owned sandbox broker that forwards them.
    pub fn append_utility_args(&self, command: &mut std::process::Command) {
        command
            .arg(&self.model)
            .arg(&self.source_vocabulary)
            .arg(&self.target_vocabulary)
            .arg(&self.shortlist)
            .arg(self.precision.as_str());
    }

    /// Resolve a pair such as `enes` or `enja` in an already provisioned model directory.
    ///
    /// A complete split vocabulary takes precedence over a joint vocabulary.
    /// Prefer the alphas model when both model generations are present.
    pub fn discover(directory: &Path, pair: &str) -> io::Result<Self> {
        if !(4..=32).contains(&pair.len())
            || !pair
                .bytes()
                .all(|byte| byte.is_ascii_alphabetic() || byte == b'-')
            || pair.starts_with('-')
            || pair.ends_with('-')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid registry pair",
            ));
        }
        let directory = std::path::absolute(directory)?;
        let alpha = directory.join(format!("model.{pair}.intgemm.alphas.bin"));
        let legacy = directory.join(format!("model.{pair}.intgemm8.bin"));
        let (model, precision) = if alpha.is_file() {
            (alpha, GemmPrecision::Int8ShiftAlphaAll)
        } else {
            (required(legacy)?, GemmPrecision::Int8ShiftAll)
        };
        let source = directory.join(format!("srcvocab.{pair}.spm"));
        let target = directory.join(format!("trgvocab.{pair}.spm"));
        let (source_vocabulary, target_vocabulary) = if source.exists() || target.exists() {
            (required(source)?, required(target)?)
        } else {
            let joint = required(directory.join(format!("vocab.{pair}.spm")))?;
            (joint.clone(), joint)
        };
        let shortlist = required(directory.join(format!("lex.50.50.{pair}.s2t.bin")))?;
        Ok(Self {
            model,
            source_vocabulary,
            target_vocabulary,
            shortlist,
            precision,
        })
    }
}

fn required(path: PathBuf) -> io::Result<PathBuf> {
    if path.is_file() {
        Ok(path)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing model asset {}", path.display()),
        ))
    }
}
