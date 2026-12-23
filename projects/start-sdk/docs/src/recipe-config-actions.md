# Create Configuration Actions

Many services need user-configurable settings — log levels, feature toggles, resource limits. On StartOS, these are presented as actions with input forms. The user fills out the form, and the handler writes the values to a file model.

## Solution

Use `sdk.Action.withInput()` with an `InputSpec` built from `Value.select()`, `Value.number()`, `Value.toggle()`, `Value.triState()`, etc. The prefill function reads current values from a file model with `.read().once()`. The handler writes new values with `fileModel.merge()`, which preserves any keys not in the input.

**Reference:** [Actions](actions.md#action-with-input) · [File Models](file-models.md)
