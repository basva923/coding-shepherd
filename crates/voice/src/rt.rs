//! Thin layer over ONNX Runtime (`ort`): one process-wide environment and a
//! few helpers so the model code stays free of runtime plumbing.

use std::path::Path;
use std::sync::OnceLock;

use ort::environment::Environment;
use ort::session::Session;
use ort::value::{DynValue, Tensor, TensorRef};

use crate::{Result, VoiceError};

pub(crate) fn err(context: &str, e: impl std::fmt::Display) -> VoiceError {
    VoiceError(format!("{context}: {e}"))
}

/// ONNX Runtime allows exactly one environment per process, and it must
/// outlive every session, so it lives in a static.
fn env() -> Result<&'static Environment> {
    static ENV: OnceLock<std::result::Result<Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| ort::init().with_name("shepherd-voice").with_telemetry(false).build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| VoiceError(format!("cannot initialise ONNX Runtime: {e}")))
}

/// Load one model file with `threads` intra-op threads.
pub(crate) fn session(path: &Path, threads: usize) -> Result<Session> {
    let ctx = || format!("cannot load model {}", path.display());
    if !path.is_file() {
        return Err(VoiceError(format!("{}: file not found", ctx())));
    }
    Session::builder(env()?)
        .map_err(|e| err(&ctx(), e))?
        .with_intra_threads(threads.max(1))
        .map_err(|e| err(&ctx(), e))?
        // Without the arena, memory that one long utterance needed goes
        // back to the system instead of staying reserved: a server keeps
        // these models loaded for days.
        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
        .map_err(|e| err(&ctx(), e))?
        .with_memory_pattern(false)
        .map_err(|e| err(&ctx(), e))?
        .commit_from_file(path)
        .map_err(|e| err(&ctx(), e))
}

pub(crate) fn has_input(session: &Session, name: &str) -> bool {
    session.inputs().iter().any(|i| i.name() == name)
}

/// Fail early (at load time) when a model file is not the model we expect.
pub(crate) fn require_inputs(session: &Session, file: &str, names: &[&str]) -> Result<()> {
    for name in names {
        if !has_input(session, name) {
            let have: Vec<&str> = session.inputs().iter().map(|i| i.name()).collect();
            return Err(VoiceError(format!("{file}: unexpected model, input `{name}` missing (has: {})", have.join(", "))));
        }
    }
    Ok(())
}

pub(crate) fn tensor_f32(shape: &[usize], data: Vec<f32>) -> Result<Tensor<f32>> {
    Tensor::from_array((shape.to_vec(), data)).map_err(|e| err("cannot create tensor", e))
}

pub(crate) fn tensor_i64(shape: &[usize], data: Vec<i64>) -> Result<Tensor<i64>> {
    Tensor::from_array((shape.to_vec(), data)).map_err(|e| err("cannot create tensor", e))
}

pub(crate) fn tensor_i32(shape: &[usize], data: Vec<i32>) -> Result<Tensor<i32>> {
    Tensor::from_array((shape.to_vec(), data)).map_err(|e| err("cannot create tensor", e))
}

pub(crate) fn view_f32<'a>(shape: &[usize], data: &'a [f32]) -> Result<TensorRef<'a, f32>> {
    TensorRef::from_array_view((shape.to_vec(), data)).map_err(|e| err("cannot create tensor", e))
}

pub(crate) fn view_i64<'a>(shape: &[usize], data: &'a [i64]) -> Result<TensorRef<'a, i64>> {
    TensorRef::from_array_view((shape.to_vec(), data)).map_err(|e| err("cannot create tensor", e))
}

/// Copy a float output tensor out as `(shape, data)`.
pub(crate) fn extract_f32(value: &DynValue, what: &str) -> Result<(Vec<usize>, Vec<f32>)> {
    let (shape, data) = value.try_extract_tensor::<f32>().map_err(|e| err(what, e))?;
    Ok((shape.iter().map(|&d| d.max(0) as usize).collect(), data.to_vec()))
}
