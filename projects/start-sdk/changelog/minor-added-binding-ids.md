---
release-notes: false
---

- `MultiHost.bindPort` accepts a name for the binding, with the container port in the new `internalPort` option. The external port, the user's address choices and the exported interfaces belong to the name, so a service that must listen on the port it advertises can remap its internal port to the one StartOS assigned. Passing a port number works as before.
- Bindings are looked up by `bindId` in `sdk.host.getBridgeAddress`, `utils.filledAddress`, `sdk.getServicePortForward` and URL plugin metadata. `internalPort` is deprecated there and still accepted.
- Add `MultiHost.retireBinding`, which takes a binding's name or port. `retirePort` is deprecated.
- Packages built with this SDK require StartOS 0.4.4 or later.
