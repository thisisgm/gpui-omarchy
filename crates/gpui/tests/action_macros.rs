use gpui::{Action, actions};
use gpui_macros::register_action;
use schemars::JsonSchema;
use serde::Deserialize;

#[test]
fn test_action_macros() {
    actions!(
        test_only,
        [
            SomeAction,
            /// Documented action
            SomeActionWithDocs,
        ]
    );

    #[derive(PartialEq, Clone, Deserialize, JsonSchema, Action)]
    #[action(namespace = test_only)]
    #[serde(deny_unknown_fields)]
    struct AnotherAction;

    #[derive(PartialEq, Clone, gpui::private::serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RegisterableAction {}

    register_action!(RegisterableAction);

    impl gpui::Action for RegisterableAction {
        fn boxed_clone(&self) -> Box<dyn gpui::Action> {
            unimplemented!()
        }

        fn partial_eq(&self, _action: &dyn gpui::Action) -> bool {
            unimplemented!()
        }

        fn name(&self) -> &'static str {
            unimplemented!()
        }

        fn name_for_type() -> &'static str
        where
            Self: Sized,
        {
            unimplemented!()
        }

        fn build(_value: serde_json::Value) -> anyhow::Result<Box<dyn gpui::Action>>
        where
            Self: Sized,
        {
            unimplemented!()
        }
    }
}

#[test]
fn derive_action_builds_empty_structs() {
    #[derive(Clone, PartialEq, Action)]
    #[action(namespace = test_only)]
    struct Unit;

    #[derive(Clone, PartialEq, Action)]
    #[action(namespace = test_only)]
    struct Braced {}

    #[derive(Clone, PartialEq, Action)]
    #[action(namespace = test_only)]
    struct Tuple();

    fn assert_builds<A: Action>(expected: A) {
        let action = A::build(serde_json::json!({})).unwrap();
        assert!(action.partial_eq(&expected));
        assert!(A::action_json_schema(&mut schemars::SchemaGenerator::default()).is_none());
    }

    assert_builds(Unit);
    assert_builds(Braced {});
    assert_builds(Tuple());
}
