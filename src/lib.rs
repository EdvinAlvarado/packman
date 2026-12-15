use color_eyre::eyre::{Result, eyre};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// --- Structs ----------------------------
#[derive(Debug, Serialize, Deserialize)]
pub struct PkgBuilder {
    pub package: Package,
    source: Source,
    depends: Option<Dependencies>,
    relations: Option<Relations>,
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
        Ok(packman_srcdir()?.join(self.namever()))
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
        std::fs::create_dir_all(&srcdir)?;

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
}

// --- Functions ----------------------------
/// Errors if the `PACKMAN_SRCDIR` environment variable is not set and the path doesn' exist or if the current directory cannot be determined.
fn packman_srcdir() -> Result<PathBuf> {
    let packsrc = std::env::var("PACKMAN_SRCDIR")
        .map(PathBuf::from)
        .map(|p| (p.exists(), p));
    match packsrc {
        Ok((true, p)) => Ok(p),
        Ok((false, _)) => Err(eyre!("PACKMAN_SRCDIR is set but the path does not exist.")),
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
