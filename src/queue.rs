//! Serialize queue snapshots and keep a recovery copy of the latest saved state.
use crate::manifest::write_atomic;
use anyhow::{Context,Result};
use serde::{Serialize,de::DeserializeOwned};
use std::{fs,io::ErrorKind,path::{Path,PathBuf}};

#[derive(Default)]
pub struct QueueStore {
    pub warning: Option<String>,
    pub dirty: bool,
    blocked: bool,
}

fn read<T: DeserializeOwned>(path:&Path) -> Result<Option<Vec<T>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind()==ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn backup(path:&Path)->PathBuf {path.with_extension("json.bak")}

impl QueueStore {
    pub fn load<T:DeserializeOwned>(path:&Path) -> (Self,Vec<T>) {
        let mut store=Self::default();
        let primary=read(path);
        if let Ok(Some(items))=primary {return (store,items);}
        let fallback=read(&backup(path));
        if matches!(primary,Ok(None)) && matches!(fallback,Ok(None)) {return (store,vec![]);}
        if let Ok(Some(items))=fallback {
            store.warning=Some("The queue was recovered from its backup. Check the restored jobs before resuming.".into());
            return (store,items);
        }
        store.blocked=true;
        store.warning=Some("Queue storage is unreadable. Existing files are preserved. New changes are temporary. Restore jobs.json or jobs.json.bak and restart.".into());
        (store,vec![])
    }

    pub fn save<T:Serialize>(&mut self,path:&Path,items:&[T]) {
        if self.blocked {return;}
        let result=(|| -> Result<()> {
            let bytes=serde_json::to_vec_pretty(items)?;
            if let Some(parent)=path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).context("Cannot create queue folder")?;
            }
            // Write the current list to both files so a successful Clear also clears the backup.
            write_atomic(path,&bytes).context("Cannot save queue")?;
            write_atomic(&backup(path),&bytes).context("Cannot update queue backup")?;
            Ok(())
        })();
        self.dirty=result.is_err();
        self.warning=result.err().map(|err| format!("{err}. Check free space and folder permissions. Retrying automatically."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp()->PathBuf {
        let d=std::env::temp_dir().join(format!("cb-queue-{}",uuid::Uuid::new_v4()));
        fs::create_dir(&d).unwrap();
        d
    }
    #[test]
    fn backup_recovers_and_clear_persists() {
        let dir=temp();let path=dir.join("jobs.json");
        let (mut s,items)=QueueStore::load::<u64>(&path);
        assert!(items.is_empty() && s.warning.is_none());
        s.save(&path,&[5u64,9]);
        fs::write(&path,b"[").unwrap();
        let (mut s,items)=QueueStore::load::<u64>(&path);
        assert_eq!(items,[5,9]); assert!(s.warning.is_some());
        s.save::<u64>(&path,&[]);
        fs::remove_file(&path).unwrap();
        assert!(QueueStore::load::<u64>(&path).1.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn unreadable_state_is_preserved() {
        let dir=temp();let path=dir.join("jobs.json");
        fs::write(&path,b"invalid").unwrap();
        let (mut s,_)=QueueStore::load::<u64>(&path);
        s.save(&path,&[1]);
        assert!(s.warning.is_some());assert_eq!(fs::read(&path).unwrap(),b"invalid");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn write_failure_is_visible_until_retry() {
        let dir=temp();let path=dir.join("jobs.json");
        let mut s=QueueStore::default();
        fs::create_dir(&path).unwrap();
        s.save(&path,&[2]);
        assert!(s.dirty && s.warning.is_some());
        fs::remove_dir(&path).unwrap();
        s.save(&path,&[3]);
        assert!(!s.dirty && s.warning.is_none());
        assert_eq!(QueueStore::load::<u64>(&path).1,[3]);
        fs::remove_dir_all(dir).unwrap();
    }
}
