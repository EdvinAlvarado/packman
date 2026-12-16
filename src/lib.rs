use color_eyre::eyre::{eyre, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::ExitStatus;
use std::time::{Duration, Instant};
use tempfile;

// --- Structs ----------------------------
#[derive(Debug, Serialize, Deserialize)]
pub struct PkgBuilder {
    pub package: Package,
    source: Source,
    depends: Option<Dependencies>,
    relations: Option<Relations>,
    scripts: Option<Scripts>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub release: u32,
    description: String,
    arch: String,
    license: String,
    url: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Source {
    checksums: Vec<String>,
    sources: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Dependencies {
    runtime: Option<Vec<String>>,
    build: Option<Vec<String>>,
    opt: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Relations {
    provides: Option<Vec<String>>,
    conflicts: Option<Vec<String>>,
    replaces: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Scripts {
    prepare: Option<Vec<String>>,
    build: Option<Vec<String>>,
    package: Option<Vec<String>>,
}

// --- Implementations ----------------------------
/// Implements ordering for Package based on version and release.
/// The version is split into parts by '.', and each part is compared as an integer.
/// If the versions are equal, the release number is compared.
/// If the version string cannot be parsed into integers, it is considered less than a valid
/// version.
impl Ord for Package {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let old_parts: Vec<u32> = match other
            .version
            .split('.')
            .map(str::parse::<u32>)
            .collect::<Result<_, _>>()
        {
            Ok(parts) => parts,
            Err(_) => {
                return std::cmp::Ordering::Less;
            }
        };
        let new_parts: Vec<u32> = match self
            .version
            .split('.')
            .map(str::parse::<u32>)
            .collect::<Result<_, _>>()
        {
            Ok(parts) => parts,
            Err(_) => {
                return std::cmp::Ordering::Less;
            }
        };

        for (old_part, new_part) in old_parts.iter().zip(new_parts.iter()) {
            if new_part > old_part {
                return std::cmp::Ordering::Greater;
            } else if new_part < old_part {
                return std::cmp::Ordering::Less;
            }
        }

        if new_parts.len() > old_parts.len() || self.release > other.release {
            return std::cmp::Ordering::Greater;
        } else if self.release < other.release {
            return std::cmp::Ordering::Less;
        }

        std::cmp::Ordering::Equal
    }
}

impl PartialOrd for Package {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PkgBuilder {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.package.cmp(&other.package)
    }
}

impl PartialOrd for PkgBuilder {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for PkgBuilder {
    fn eq(&self, other: &Self) -> bool {
        self.package == other.package
    }
}

impl Eq for PkgBuilder {}

impl PkgBuilder {
    fn srcdir(&self) -> Result<PathBuf> {
        Ok(get_dir_from_env_or_curr("PACKMAN_SRCDIR")?.join(self.namever()))
    }
    fn pkgfile(&self) -> Result<PathBuf> {
        Ok(get_dir_from_env_or_curr("PACKMAN_PKGDIR")?.join(format!("{}.tar.zst", self.namever())))
    }
    fn variable_replacer(&self, input: &str) -> String {
        input
            .replace("$pkgname", &self.package.name)
            .replace("$pkgver", &self.package.version)
            .replace("$pkgrel", &self.package.release.to_string())
    }
    fn namever(&self) -> String {
        format!(
            "{}-{}-{}",
            self.package.name, self.package.version, self.package.release
        )
    }
    fn run_cmds(&self, cmds: &[String], run_dir: &Path) -> Result<()> {
        let cmds: Vec<String> = cmds.iter().map(|cmd| self.variable_replacer(cmd)).collect();
        let script = format!("set -eu\n{}\n", cmds.join("\n"));
        Command::new("sh")
            .arg("-c")
            .arg(script)
            .current_dir(run_dir)
            .status()
            .map_err(|e| eyre!("Failed to execute script: {}", e))?
            .success()
            .then(|| ())
            .ok_or_else(|| eyre!("Script execution failed"));
        Ok(())
    }
    fn package_dir(&self, dir: &Path) -> Result<()> {
        let out = self.pkgfile()?;
        let buf = std::io::BufWriter::with_capacity(1 << 20, fs::File::create(out.clone())?);
        let enc = zstd::stream::write::Encoder::new(buf, 3)?; // level 0..=22; 3 = default, 19/22 = max
        let mut tar = tar::Builder::new(enc);

        tar.follow_symlinks(false); // store symlinks as links, never dereference them
        tar.append_dir_all("", dir)?; // "" is the key: strip `dir` from entry paths

        let enc = tar.into_inner()?; // writes the tar end-of-archive blocks
        let mut buf = enc.finish()?; // closes the zstd frame and returns the BufWriter
        buf.flush()?; // optionally: buf.into_inner()?.sync_all()?;
        Ok(())
    }

    pub fn from_file(file: &Path) -> Result<PkgBuilder> {
        toml::from_str(&std::fs::read_to_string(file)?).map_err(|e| {
            eyre!(
                "Failed: {} doesn't seem to be a valid PKGBUILD:\r\t{e}",
                file.display()
            )
        })
    }
    /// Returns the directory where it was downloaded to.
    pub fn download(&self) -> Result<PathBuf> {
        let srcdir = self.srcdir()?;
        fs::create_dir_all(&srcdir)?;
        println!("Downloading sources to {}", srcdir.display());

        for source in &self.source.sources {
            let url = self.variable_replacer(source);
            let filename = url
                .split('/')
                .next_back()
                .ok_or_else(|| eyre!("Invalid URL: {}", url))?;
            let filepath = srcdir.join(filename);

            if filepath.exists() {
                println!("File {filename} already exists, skipping download.");
            } else {
                println!("Downloading {filename}...");
                download(&url, &filepath)?;
            }
        }
        Ok(srcdir)
    }
    /// builds the package and returns the path to the built package.
    /// Copies all the files in srcdir to a temporary directory, runs the prepare, build and package scripts if they exist, and then packages the temporary directory into a tar.zst file in pkgdir.
    /// The scripts are run in the temporary directory, and can use the variables $pkgname, $pkgver and $pkgrel to refer to the package name, version and release respectively.
    /// The scripts are run in the order: prepare, build, package. If any of the scripts fail, the build fails.
    /// The scripts are combined into a single shell script and run with `sh -c`. The scripts are run with `set -eu` to exit on error and treat unset variables as errors.
    pub fn build(&self) -> Result<PathBuf> {
        let build_dir = tempfile::tempdir()?;
        let pkgdir = build_dir.path().join("pkgdir");
        fs::create_dir_all(&pkgdir)?;
        let srcdir = self.srcdir()?;

        for entry in fs::read_dir(&srcdir)? {
            let entry = entry?;
            let dest_path = build_dir.path().join(entry.file_name());
            fs::copy(entry.path(), dest_path)?;
        }

        match self.scripts {
            Some(ref scripts) => {
                scripts
                    .prepare
                    .as_ref()
                    .map_or(Ok(()), |cmds| self.run_cmds(cmds, build_dir.path()))?;
                scripts
                    .build
                    .as_ref()
                    .map_or(Ok(()), |cmds| self.run_cmds(cmds, build_dir.path()))?;
                scripts
                    .package
                    .as_ref()
                    .map_or(Ok(()), |cmds| self.run_cmds(cmds, build_dir.path()))?;
            }
            None => {
                ();
            }
        }
        self.package_dir(&pkgdir)?;
        let pkgfile = self.pkgfile()?;
        if pkgfile.exists() {
            println!("Package built successfully: {}", pkgfile.display());
            Ok(pkgfile)
        } else {
            return Err(eyre!(
                "Package build failed: {} not found",
                pkgfile.display()
            ));
        }
    }
}

// --- Functions ----------------------------
fn get_dir_from_env_or_curr(var_name: &str) -> Result<PathBuf> {
    let dir = std::env::var(var_name)
        .map(PathBuf::from)
        .map(|p| (p.exists(), p));
    match dir {
        Ok((true, p)) => Ok(p),
        Ok((false, p)) => {
            fs::create_dir_all(&p).map_err(|e| eyre!("Failed to create {}: {}", var_name, e))?;
            Ok(p)
        }
        Err(_) => {
            std::env::current_dir().map_err(|e| eyre!("Failed to get current directory: {}", e))
        }
    }
}

fn human(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    if b >= K * K * K {
        format!("{:.2} GiB", b / K / K / K)
    } else if b >= K * K {
        format!("{:.2} MiB", b / K / K)
    } else if b >= K {
        format!("{:.1} KiB", b / K)
    } else {
        format!("{bytes} B")
    }
}

fn download(url: &str, dest: &Path) -> Result<u64> {
    let mut resp = reqwest::blocking::get(url)?.error_for_status()?;
    let total = resp.content_length();
    let mut file = std::fs::File::create(dest)?;

    let mut buf = vec![0u8; 64 * 1024];
    let (mut done, start, mut tick) = (0u64, Instant::now(), Instant::now());

    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;

        if tick.elapsed() >= Duration::from_millis(250) || Some(done) == total {
            tick = Instant::now();
            let pct = total
                .map(|t| format!("{:5.1}%", done as f64 * 100.0 / t as f64))
                .unwrap_or_else(|| "  ?  ".to_string());
            let mib_s = done as f64 / start.elapsed().as_secs_f64().max(1e-9) / 1_048_576.0;
            let of = total.map_or_else(|| "?".to_string(), human);
            eprint!("\r{pct}  {} / {}  {mib_s:.1} MiB/s\x1b[K", human(done), of);
        }
    }

    file.flush()?;
    eprintln!();
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_download() -> Result<()> {
        let pkgbuild_file = PathBuf::from("test/hello.toml");
        let pkgbuild = PkgBuilder::from_file(&pkgbuild_file)?;
        let download_dir = pkgbuild.download()?;
        assert!(download_dir.exists());
        assert!(download_dir.read_dir()?.next().is_some()); // Check if the directory is not empty
        fs::remove_dir_all(download_dir)?; // Clean up after test
        Ok(())
    }
}
