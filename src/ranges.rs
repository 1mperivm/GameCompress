//! Packing policy shared by external GVA copies and managed Steam installs.
//! This is separate from the WOF heat map and the startup prefetch list.
use crate::{library::Game, play, tuning::Profile};
use anyhow::{Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) fn session_path(game: &Game) -> Option<PathBuf> {
    if game.dense || game.link.is_some() || game.workshop_owner.is_some() || game.guard.is_some() {
        return None;
    }
    let suffix = match game.steam {
        Some(id) => format!("gva.{id}.{}.heat", play::manifest(&game.root, id).ok()?),
        None => "gva.heat".into(),
    };
    Some(game.file(&suffix))
}

// The filesystem process produces this file only after successfully committing
// the game session. Replace the previous map atomically. Do not accumulate a
// single streaming pass into a hot region over four different launches.
pub(crate) fn publish(source: &Path, target: &Path) -> Result<()> {
    let mut file = fs::File::open(source)?;
    let len = file.metadata()?.len();
    ensure!(
        len > 2 && len <= 96 << 20,
        "Empty or oversized read history"
    );
    let dir = target.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    ensure!(
        std::io::copy(&mut file, &mut tmp)? == len,
        "Short read profile"
    );
    tmp.as_file().sync_all()?;
    tmp.persist(target)?;
    Ok(())
}

#[derive(Default)]
pub(crate) struct Packing {
    profile: Profile,
    heat: Option<PathBuf>,
}

impl Packing {
    pub(crate) fn for_game(g: &Game) -> Self {
        let mut profile = Profile::default();
        profile.frame_ms = crate::display::budget(g).0;
        if let Some(t) = &g.before {
            profile.mean_fps = t.avg;
            profile.frame_p99_ms = t.p99;
            profile.display_hz = t.screen.hz;
        }
        if let Some(t) = g.plan.as_ref().and_then(|p| p.trials.first()) {
            profile.plain_mib_s = t.speed;
            profile.random_p95_us = t.p95;
        }
        // Prefer the last confirmed game session. With no fine-grained map
        // the worker preserves ordinary Dense boundaries across entire files.
        let heat = session_path(g).and_then(|path| {
            if path.is_file() {
                Some(path)
            } else {
                let etw = g.file("heat");
                etw.is_file().then_some(etw)
            }
        });
        Self { profile, heat }
    }

    pub(crate) fn configure(&self, c: &mut Command) -> Result<()> {
        c.env_remove("GAMEVAULT_HEAT")
            .env_remove("GAMEVAULT_COVERED")
            .env("GAMEVAULT_DENSE", "1")
            .env("GAMEVAULT_PROFILE", serde_json::to_string(&self.profile)?);
        if let Some(ref path) = self.heat {
            c.env("GAMEVAULT_HEAT", path);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn published_map_follows_the_steam_build() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join(r"steamapps\common\Test game");
        fs::create_dir_all(&root)?;
        let g = Game {
            root,
            steam: Some(21),
            ..Default::default()
        };
        let acf = dir.path().join(r"steamapps\appmanifest_21.acf");
        let write_manifest = |build| {
            fs::write(
                &acf,
                format!(
                    "\"appid\" \"21\"\n\"installdir\" \"Test game\"\n\"StateFlags\" \"4\"\n\"buildid\" \"{build}\"\n"
                ),
            )
        };
        write_manifest(18)?;
        let path = session_path(&g).unwrap();
        let data = br#"{"level.bin":{"size":1000,"regions_32k":{"0":4}}}"#;
        let src = dir.path().join("capture");
        fs::write(&src, data)?;
        publish(&src, &path)?;
        assert_eq!(Packing::for_game(&g).heat, Some(path.clone()));
        fs::write(&src, b"{}")?;
        assert!(publish(&src, &path).is_err());
        assert_eq!(fs::read(&path)?, data);
        assert!(
            Packing::for_game(&Game {
                dense: true,
                ..g.clone()
            })
            .heat
            .is_none()
        );
        write_manifest(19)?;
        assert!(Packing::for_game(&g).heat.is_none());
        Ok(())
    }
}
