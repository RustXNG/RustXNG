use rustxng::engine::{EngineRegistry, Method};
use rustxng::query::Query;
use rustxng::settings::EngineConfig;

fn query(value: &str) -> Query {
    Query::parse(value, &EngineRegistry::default(), &[])
}

#[test]
fn reads_the_key_from_the_environment_only_when_config_has_none() {
    let c = EngineConfig::new("tinysearch", "tinysearch", "tiny", &["general", "web"]);
    // SAFETY: the only test in this binary, so no other thread reads the environment.
    unsafe { std::env::remove_var("TINYFISH_API_KEY") };
    let error = rustxng::engines::build(&c).err().unwrap();
    assert!(error.contains("TINYFISH_API_KEY"));
    unsafe { std::env::set_var("TINYFISH_API_KEY", " env-tinyfish-key\n") };
    let request = rustxng::engines::build(&c)
        .unwrap()
        .build_request(&query("rust"), 1)
        .unwrap();
    assert_eq!(request.headers["x-api-key"], "env-tinyfish-key");
    let mut configured = c.clone();
    configured.api_key = Some("synthetic-tinyfish-key".into());
    let request = rustxng::engines::build(&configured)
        .unwrap()
        .build_request(&query("rust"), 1)
        .unwrap();
    assert_eq!(request.headers["x-api-key"], "synthetic-tinyfish-key");
    assert_eq!(request.method, Method::Get);
    unsafe { std::env::remove_var("TINYFISH_API_KEY") };
}
