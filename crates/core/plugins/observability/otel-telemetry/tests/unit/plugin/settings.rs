use super::*;

#[test]
fn only_absence_permits_environment_fallback() {
    let mut layer = ConfigLayer {
        source: ConfigSource::User,
        status: LayerStatus::Included,
        values: Some(Default::default()),
        hash: None,
    };
    let mut used = false;
    select(layer.clone(), || {
        used = true;
        Ok(vec![])
    })
    .unwrap();
    assert!(used);
    for json in ["null", "{}", r#"{"enabled":false}"#] {
        layer
            .values
            .as_mut()
            .unwrap()
            .insert(settings::KEY.into(), serde_json::from_str(json).unwrap());
        assert!(select(layer.clone(), || panic!()).unwrap().is_empty());
    }
    layer.values.as_mut().unwrap().insert(
        settings::KEY.into(),
        serde_json::from_str(r#"{"enabled":true}"#).unwrap(),
    );
    assert!(select(layer.clone(), || panic!()).is_err());
    layer.status = LayerStatus::Invalid;
    assert!(select(layer, || panic!()).is_err());
}
