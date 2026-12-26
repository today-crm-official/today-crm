use super::*;

#[test]
fn direct_clients_do_not_share_a_bucket() {
    let forged = || {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.1".parse().unwrap());
        headers
    };
    for peer in ["192.0.2.3:1234", "[2001:db8::4]:1234"] {
        let peer: SocketAddr = peer.parse().unwrap();
        let mut headers = forged();
        Access::Direct.client_address(&mut headers, peer);
        assert_eq!(headers["x-forwarded-for"], peer.ip().to_string());
        let mut headers = forged();
        Access::Proxied(1).client_address(&mut headers, peer);
        assert_eq!(headers["x-forwarded-for"], "203.0.113.1");
        // Прокси не назвал клиента: остаётся сосед по соединению.
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", " , ".parse().unwrap());
        Access::Proxied(1).client_address(&mut headers, peer);
        assert_eq!(headers["x-forwarded-for"], peer.ip().to_string());
    }
}
