//! The files vttctl writes into its home directory (Compose files, nginx
//! config, container entrypoint), the templates it renders (Dockerfile,
//! backup index page) and the `/admin` web page, embedded at build time by
//! `build.rs`.

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/embedded.rs"));
}

pub use embedded::{HOME, TEMPLATES, WEB};

fn find(set: &'static [(&'static str, &'static [u8])], name: &str) -> Option<&'static [u8]> {
    set.binary_search_by(|(n, _)| (*n).cmp(name)).ok().map(|i| set[i].1)
}

/// The content of a template under `assets/templates`.
pub fn template(name: &str) -> anyhow::Result<&'static str> {
    let b = find(TEMPLATES, name).ok_or_else(|| anyhow::anyhow!("open templates/{name}: file does not exist"))?;
    std::str::from_utf8(b).map_err(|_| anyhow::anyhow!("templates/{name} is not UTF-8"))
}

/// A file mirrored into the home directory, e.g. "docker/docker-compose.yml".
pub fn home(name: &str) -> Option<&'static [u8]> {
    find(HOME, name)
}

/// A file of the `/admin` page, e.g. "admin.html".
pub fn web(name: &str) -> Option<&'static [u8]> {
    find(WEB, name)
}

#[cfg(test)]
mod tests {
    #[test]
    fn embedded() {
        assert!(super::template("Dockerfile.tmpl").unwrap().contains("FROM alpine"));
        assert!(super::home("docker/docker-compose.yml").is_some());
        assert!(super::template("nope").is_err());
    }
}
