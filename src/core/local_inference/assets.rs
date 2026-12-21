//! Pinned, local-only assets. Hold no-write/no-delete handles through server shutdown.
use super::{Budget, failure};
use crate::domain::{Diagnostic, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
};
use windows::Win32::{
    Foundation::HANDLE,
    Security::Cryptography::{
        BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash,
        BCryptFinishHash, BCryptHashData,
    },
    Storage::FileSystem::*,
};

pub(super) const MODEL: &str = "Qwen3VL-4B-Instruct-Q4_K_M.gguf";
pub(super) const PROJECTOR: &str = "mmproj-Qwen3VL-4B-Instruct-Q8_0.gguf";

const MODELS: [(&str, &str); 2] = [
    (
        MODEL,
        "66358cb18bb6b3b1b6675aa412c7a88ef01d228f481184d13668e5201c730a0a",
    ),
    (
        PROJECTOR,
        "30ba2c7dd3127a4561b6cba9d13d0f711c91bdb38742e2f56d73c8cb596bd06d",
    ),
];

// Server executable and every distributed DLL, including dynamically loaded backends.
// b13171-verified.zip SHA-256 71436f810fce3195ce5f90603184cc14da31f5401c60d1624ef8c723ff74a0cd.
#[rustfmt::skip]
const RUNTIME:&[(&str,&str)]=&[
    ("ggml-base.dll","98b61e5f1fa447c1805d7599ab1ddcccd70251c82079d5c3f27f7fbef0a7cac9"),
    ("ggml-cpu-alderlake.dll","a549250affa980778027b7111c26324e6e68e53caf3c57ca28e32f6b97c07686"),
    ("ggml-cpu-cannonlake.dll","906ba35ce7df2ab5b47a387229c1ebc69caaf5d1d025ddcdf8f8abeac6dd5740"),
    ("ggml-cpu-cascadelake.dll","b8d527157d9e842aba89430868cd6b6d27b24cc2a6d30fdf56cba7761ef214ba"),
    ("ggml-cpu-cooperlake.dll","a1c0213789442dcf66f43755a73bcbc42354adef2a545de2b5fb38c2d9c0c508"),
    ("ggml-cpu-haswell.dll","e1be941ade1082d8b04b3aedc382348d9be19ce0d21f505c12596bc9d200670d"),
    ("ggml-cpu-icelake.dll","94ec674c20a8cae73b556791fdcf557a9d801de0c7575c51a1dc92c2e057050a"),
    ("ggml-cpu-ivybridge.dll","0ad30830ba11692cbc985875037a1600b892aec90380782e71430f5c3157e17f"),
    ("ggml-cpu-piledriver.dll","b6904559a6e1cd644557bd0e6047aa88f1fa3105c9de74c058461e6929f00aac"),
    ("ggml-cpu-sandybridge.dll","6ca06a8b28d010af5880e3ee9f7214974281b79f94de7aaf562ac5ca3d602fd5"),
    ("ggml-cpu-sapphirerapids.dll","8e24c7977d6252b2271c9f27c286817241546c9654d4d60020d470fd8fbedb5c"),
    ("ggml-cpu-skylakex.dll","cae807d6d236aa286a7a4f1a6f8a411c4774561d2f3057308fd47d16d6d70acf"),
    ("ggml-cpu-sse42.dll","20529e3d659ec44e8edb0f577788e6f264d04a35a17b7bbafd0ecf8f583079f1"),
    ("ggml-cpu-x64.dll","fd4957f8306ae6fbf67282a1cad9ba0cd9a74630e7763f1296a85d8931e7bfa8"),
    ("ggml-cpu-zen4.dll","b64fe9d85be2c679e486901a8149afee27fbbaa636b49f540908c91d5f3c30bc"),
    ("ggml-rpc.dll","f7b55a62eeac0055bd18bdf9fbba9dde8c5b87a4056804dc45f8777f73cffe3b"),
    ("ggml-vulkan.dll","8d253880afd92677c8c51629a5bfaf5f6bf6be96571d9a4f39738b43f97f067c"),
    ("ggml.dll","5287c4d70ff6b95af6fa4404657f4ecd703090b22d37edf84c3cb03860239a55"),
    ("libomp.dll","1e4222f195d84e7355109d778e751dfe3c085e42c947f7fe3d7853181329dd40"),
    ("llama-batched-bench-impl.dll","3cd931667c49b761a1752797cdf74a7ad1932d91490383c9699de579fcd535c7"),
    ("llama-bench-impl.dll","4e9b3f8f5ae9da70e79b16cb6bf21e5b046388739b377bdb6f7e02bf77a9b36e"),
    ("llama-cli-impl.dll","36c21812917bd76e718d25187335e4837594038483917cf107a033f27ec185d1"),
    ("llama-common.dll","464eabe4fb2f37e2c517e7e4b670238bd43bc7916283c2f6d32e96eedc6402de"),
    ("llama-completion-impl.dll","dc16eb90d25eb7752d5b7b5d42bcda0237f1402b1586cca2e2c419f71213b66f"),
    ("llama-fit-params-impl.dll","c419ed8a8e659562e1aad467dfd0716423b729eedc7d427ec52fbd3840cc5b33"),
    ("llama-perplexity-impl.dll","e51818b17149a8109b3ae7c8b62891c6f4b7d903293a188af131fe3f08ce8d2c"),
    ("llama-quantize-impl.dll","2ca726603d79733128076217265ca51b3a193d0709fced4037b4b2de08eda32d"),
    ("llama-server-impl.dll","a8ab4e81483359fd9a684af64518026caf326c4ed0afbf67f36d6753b15b2a33"),
    ("llama-server.exe","8f3d4c007ce18d85ceb1258030510c4270a4a6d4cc6273a29ac348d4a580f9a9"),
    ("llama.dll","487bdf111f932819f892907f4b66c0dac21a4bb8380374ed1f42b931cecd10c2"),
    ("mtmd.dll","6567296e0f8560075027600ba4c76231148f07d2bcc4d29941b0c12c099bde88"),
];

pub(super) struct Verified {
    pub(super) bin: PathBuf,
    pub(super) temp: PathBuf,
    _locks: Vec<File>,
}

fn invalid() -> Diagnostic {
    failure("E_MODEL_LOCAL_ASSETS")
}

fn open(path: &Path, dir: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    if dir {
        options
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0);
    } else {
        options
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags((FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OPEN_REPARSE_POINT).0);
    }
    let file = options.open(path).map_err(|_| invalid())?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| invalid())?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0) != dir
        || (!dir && info.nNumberOfLinks != 1)
    {
        return Err(invalid());
    }
    Ok(file)
}

struct Hash(BCRYPT_HASH_HANDLE);
impl Drop for Hash {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyHash(self.0);
        }
    }
}

fn pin(path: &Path, expected: &str, buffer: &mut [u8], budget: &Budget<'_>) -> Result<File> {
    let mut file = open(path, false)?;
    // Native CNG keeps a full cold-start hash practical for multi-GB weights
    // even in unoptimized builds. Do not substitute timestamps or cached hashes.
    let mut hash = BCRYPT_HASH_HANDLE::default();
    unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, None, None, 0) }
        .ok()
        .map_err(|_| invalid())?;
    let digest = Hash(hash);
    loop {
        budget.check()?;
        let n = file.read(buffer).map_err(|_| invalid())?;
        if n == 0 {
            break;
        }
        unsafe { BCryptHashData(digest.0, &buffer[..n], 0) }
            .ok()
            .map_err(|_| invalid())?;
    }
    let mut bytes = [0u8; 32];
    unsafe { BCryptFinishHash(digest.0, &mut bytes, 0) }
        .ok()
        .map_err(|_| invalid())?;
    if bytes.iter().map(|b| format!("{b:02x}")).collect::<String>() != expected {
        return Err(invalid());
    }
    Ok(file)
}

// No unpinned plugin, side-by-side resolver or redirection in the loader's directory.
fn inventory(root: &Path, bin: bool) -> Result<()> {
    for entry in fs::read_dir(root).map_err(|_| invalid())? {
        let entry = entry.map_err(|_| invalid())?;
        let filename = entry.file_name();
        let name = filename.to_str().ok_or_else(invalid)?;
        let attr = entry.metadata().map_err(|_| invalid())?.file_attributes();
        if attr & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(invalid());
        }
        let lower = name.trim_end_matches([' ', '.']).to_ascii_lowercase();
        if (bin && attr & FILE_ATTRIBUTE_DIRECTORY.0 != 0)
            || lower.ends_with(".local")
            || lower.ends_with(".manifest")
            || (lower.ends_with(".dll") && (!bin || !RUNTIME.iter().any(|(file, _)| *file == name)))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

impl Verified {
    pub(super) fn check(&self) -> Result<()> {
        inventory(self.bin.parent().ok_or_else(invalid)?, false)?;
        inventory(&self.bin, true)
    }
}

pub(super) fn verify(budget: &Budget<'_>) -> Result<Verified> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let package = root.join(".tools/wx-vlm");
    let bin = package.join("llama-b13171");
    let temp = root.join(".tmp");
    let mut locks = Vec::new();
    for path in bin.ancestors().collect::<Vec<_>>().into_iter().rev() {
        locks.push(open(path, true)?);
    }
    if !temp.exists() {
        fs::create_dir(&temp).map_err(|_| invalid())?;
    }
    locks.push(open(&temp, true)?);
    let mut verified = Verified {
        bin,
        temp,
        _locks: locks,
    };
    verified.check()?;
    let mut buffer = vec![0u8; 1024 * 1024];
    for (dir, files) in [(&verified.bin, RUNTIME), (&package, &MODELS[..])] {
        for (file, sha) in files {
            verified
                ._locks
                .push(pin(&dir.join(file), sha, &mut buffer, budget)?);
        }
    }
    verified.check()?;
    Ok(verified)
}

#[cfg(test)]
#[test]
fn synthetic_asset_pins_reject_missing_changed_linked_and_extra_plugins() {
    use sha2::{Digest, Sha256};
    let temp = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(".tmp")
        .join(format!("model-pin-{:016x}", getrandom::u64().unwrap()));
    fs::create_dir(&temp).unwrap();
    let file = temp.join("llama-server.exe");
    let budget = Budget {
        cancelled: None,
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(5),
    };
    let bytes = b"synthetic";
    let digest = format!("{:x}", Sha256::digest(bytes));
    assert!(pin(&file, &digest, &mut [0; 16], &budget).is_err());
    fs::write(&file, bytes).unwrap();
    let guard = pin(&file, &digest, &mut [0; 16], &budget).unwrap();
    assert!(fs::write(&file, b"changed").is_err());
    drop(guard);
    let alias = temp.join("added.DlL");
    fs::hard_link(&file, &alias).unwrap();
    assert!(inventory(&temp, true).is_err() && open(&file, false).is_err());
    fs::remove_file(alias).unwrap();
    fs::write(&file, b"changed").unwrap();
    assert!(pin(&file, &digest, &mut [0; 16], &budget).is_err());
    fs::remove_file(file).unwrap();
    fs::remove_dir(temp).unwrap();
}
