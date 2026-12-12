//! Per-user Unix transport. The database and socket have the same owner.
use orbs_server::supervisor::{serve_local_socket, LocalSupervisor};
use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
    path::PathBuf,
    sync::Arc,
};
use tokio::{net::UnixListener, sync::Mutex};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let home = match args.next() {
        None => dirs::home_dir().ok_or_else(|| anyhow::anyhow!("missing home directory"))?,
        Some(arg) if arg == "--home" => PathBuf::from(
            args.next()
                .ok_or_else(|| anyhow::anyhow!("missing home directory"))?,
        ),
        _ => anyhow::bail!("usage: orbs-server [--home PATH]"),
    };
    anyhow::ensure!(
        home.is_absolute() && args.next().is_none(),
        "expected an absolute home path"
    );
    let root = home.join(".orbs");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    let meta = fs::symlink_metadata(&root)?;
    anyhow::ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "{} must be a private directory (0700)",
        root.display()
    );
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("server.lock"))?;
    lock.try_lock()?;
    let socket = orbs_client::socket_path(&home);
    // Only the lock owner can retire a socket left behind by a crashed process.
    if let Ok(meta) = fs::symlink_metadata(&socket) {
        anyhow::ensure!(
            meta.file_type().is_socket(),
            "refusing to replace a non-socket"
        );
        match std::os::unix::net::UnixStream::connect(&socket) {
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => fs::rename(
                &socket,
                root.join(format!("stale-{}.sock", uuid::Uuid::new_v4())),
            )?,
            Err(e) => return Err(e.into()),
            Ok(_) => anyhow::bail!("Orbs is already running"),
        }
    }
    let state = LocalSupervisor::open(home)?;
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    serve_local_socket(listener, Arc::new(Mutex::new(state))).await?;
    Ok(())
}
