//! `truenas-operator crds` prints every CRD as one YAML stream.

use serde::Deserialize;

#[test]
fn crds_prints_a_yaml_stream_starting_with_provider_config() {
    let out = assert_cmd::Command::cargo_bin("truenas-operator")
        .unwrap()
        .arg("crds")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let docs: Vec<serde_yaml_ng::Value> = serde_yaml_ng::Deserializer::from_slice(&out.stdout)
        .map(|d| serde_yaml_ng::Value::deserialize(d).unwrap())
        .collect();
    assert!(!docs.is_empty());
    assert_eq!(docs[0]["spec"]["names"]["kind"], "ProviderConfig");
    assert_eq!(docs[0]["spec"]["group"], "truenas.vcc.sh");
    assert_eq!(docs[0]["spec"]["names"]["shortNames"][0], "tnpc");
    assert_eq!(docs[0]["spec"]["versions"][0]["name"], "v1alpha1");
    let spec = &docs[0]["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
    assert_eq!(
        spec["required"],
        serde_yaml_ng::Value::from(vec!["apiKeySecretRef", "url", "username"])
    );
    assert_eq!(
        spec["properties"]["apiKeySecretRef"]["properties"]["key"]["default"],
        "api-key"
    );
    // ZFS enums say `ON`/`OFF`; a YAML 1.1 reader (kubectl) takes those for booleans unless quoted.
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("- \"ON\"\n"), "no quoted ON in the stream");
    assert!(
        !text
            .lines()
            .any(|l| matches!(l.trim(), "- ON" | "- OFF" | "- yes" | "- no")),
        "an unquoted YAML 1.1 boolean"
    );
    assert_eq!(docs.len(), truenas_operator::kinds::crds().len());
}
