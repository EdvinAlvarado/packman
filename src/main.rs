use clap::Parser;
use color_eyre::eyre::{Result, eyre};
use packman::PkgBuilder;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(author, version, about)]
struct Cli {
    /// download the source files for the package
    #[arg(short, long)]
    download: bool,

    /// Packages to build
    #[arg(required = true)]
    packages: Vec<PathBuf>,
}

fn main() -> Result<()> {
    color_eyre::install()?;

    let cli = Cli::parse();

    for pkg in cli.packages {
        let pkgbuild = PkgBuilder::from_file(&pkg)?;

        if cli.download {
            pkgbuild.download().map_err(|e| {
                eyre!(
                    "Error downloading sources for package '{}': {}",
                    pkgbuild.package.name,
                    e
                )
            })?;
        }
    }

    Ok(())
}
