//! Windows that answer a program's request: started as programs of their own, closed when the
//! program that asked changes its mind (`Request.Close`).

use futures_lite::FutureExt;
use zbus::zvariant::OwnedObjectPath;

struct Request(async_channel::Sender<()>);

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    fn close(&self) {
        let _ = self.0.try_send(());
    }
}

/// What the window printed; `None` when it was closed without an answer.
/// `parent`: the window of the program that asks, as the portal names it.
pub async fn run(conn: &zbus::Connection, handle: OwnedObjectPath, parent: &str, program: &str, args: &[String]) -> Option<String> {
    let (tx, rx) = async_channel::bounded(1);
    let known = conn.object_server().at(&handle, Request(tx)).await.unwrap_or(false);
    // Dropped (the request was closed), the window goes away.
    let answer = async {
        use async_process::Stdio;
        let mut c = async_process::Command::new(program);
        c.args(args).kill_on_drop(true).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = c.spawn().ok()?;
        favor_config::open_request::dialog_of(child.id(), parent);
        child.output().await.ok()
    };
    let closed = async {
        if !known {
            futures_lite::future::pending::<()>().await;
        }
        let _ = rx.recv().await;
        None
    };
    let out = answer.or(closed).await;
    if known {
        let _ = conn.object_server().remove::<Request, _>(&handle).await;
    }
    let out = out?;
    if !out.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
    }
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}
