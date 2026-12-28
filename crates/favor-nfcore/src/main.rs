//! `favor-nfcd`: the service that owns the NFC adapter. Started by `favor-init`.

fn main() -> std::io::Result<()> {
    favor_nfcore::service::run()
}
