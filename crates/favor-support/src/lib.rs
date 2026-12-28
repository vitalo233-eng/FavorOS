//! Requests to the developers and the account of FavorOS are services of ours and not part of this repository.
//! This stand-in has what the first start needs: signing in answers "network", everything else goes on without it.

pub fn random_name() -> String {
    String::new()
}

pub mod net {
    use serde_json::Value;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Fail(pub String);

    pub fn call(_method: &str, _path: &str, _token: &str, _body: Option<&Value>) -> Result<Value, Fail> {
        Err(Fail("network".into()))
    }
}

pub mod account {
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone, Default)]
    pub struct Account {
        pub login: String,
        pub name: String,
        pub admin: bool,
        pub token: String,
        pub device: String,
    }

    pub fn path() -> PathBuf {
        PathBuf::new()
    }

    impl Account {
        pub fn load(_: &Path) -> Self {
            Self::default()
        }
        pub fn save(&self, _: &Path) -> std::io::Result<()> {
            Ok(())
        }
    }
}
