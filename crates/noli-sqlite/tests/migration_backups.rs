#![allow(clippy::unwrap_used)]

#[test]
fn pruning_retains_only_the_latest_backup_for_this_database() {
    let dir = tempfile::tempdir().unwrap();
    let removed = ["x.db.pre-migration-v1", "x.db.pre-migration-v2.tmp"];
    let retained = [
        "x.db.pre-migration-v3",
        "x.db.pre-migration-vfoo",
        "y.db.pre-migration-v1",
        "x.db-wal",
        "x.db-wal.pre-migration-v1",
        "x.db.pre-migration-v",
        "x.db.pre-migration-v4.tmp.tmp",
    ];
    for name in removed.iter().chain(&retained) {
        std::fs::write(dir.path().join(name), b"backup").unwrap();
    }
    let directory = dir.path().join("x.db.pre-migration-v5");
    std::fs::create_dir(&directory).unwrap();
    #[cfg(unix)]
    let symlink = {
        let path = dir.path().join("x.db.pre-migration-v6");
        std::os::unix::fs::symlink(dir.path().join(retained[0]), &path).unwrap();
        path
    };

    noli_sqlite::prune_migration_backups(
        &dir.path().join("x.db"),
        &dir.path().join("x.db.pre-migration-v3"),
    );

    for name in removed {
        assert!(!dir.path().join(name).exists(), "must remove {name}");
    }
    for name in retained {
        assert!(dir.path().join(name).exists(), "must retain {name}");
    }
    assert!(directory.is_dir());
    #[cfg(unix)]
    assert!(std::fs::symlink_metadata(symlink).unwrap().is_symlink());
}
