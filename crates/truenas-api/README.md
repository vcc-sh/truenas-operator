# truenas-api

Typed client for the TrueNAS JSON-RPC API. Types and one operation per method are generated at
build time from the middleware's own API dump, vendored under `specs/`; the transport is
hand-written. Pre-alpha: the generated surface arrives first, the transport after it.
