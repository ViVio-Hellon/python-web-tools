//! ブラウザ版の待ち受け。**127.0.0.1 だけ・ポートは OS が選ぶ**(契約 §4)。
//! 空きを調べてから開くのではなく、開けたものをそのまま使う(あいだに取られない)。

use std::time::Duration;

use axum::Router;
use tokio::net::TcpListener;
use tokio::sync::watch;

/// 終わるとき、返しかけの応答を待つ上限
const LAST_REPLIES: Duration = Duration::from_secs(3);

pub async fn bind() -> std::io::Result<(TcpListener, u16)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

/// `stop` が真になるまで答える。返しかけの応答は出し切る(上限つき)
pub async fn serve(listener: TcpListener, router: Router, stop: watch::Receiver<bool>) -> std::io::Result<()> {
    let asked = |mut stop: watch::Receiver<bool>| async move {
        let _ = stop.wait_for(|on| *on).await;
    };
    let server = axum::serve(listener, router).with_graceful_shutdown(asked(stop.clone()));
    tokio::select! {
        done = server => done,
        _ = async { asked(stop).await; tokio::time::sleep(LAST_REPLIES).await } => Ok(()),
    }
}
