# OpenAPI & Swagger interoperability fixtures

`openapi-3.0-schema.json` (Draft 04, retrieved from
<https://spec.openapis.org/oas/3.0/schema/2024-10-18>) and
`openapi-3.1-schema.json` (Draft 2020-12, retrieved from
<https://spec.openapis.org/oas/3.1/schema/2025-09-15>) are the official OpenAPI
Initiative schemas vendored so tests validate exports completely offline.
The OpenAPI Specification repository is distributed under Apache-2.0; its
license is included in `LICENSE.openapi-specification`.

`representative-swagger-2.0.yaml`, `representative-openapi-3.0.yaml`, and
`representative-openapi-3.1.yaml` combine Pakpos's supported request fields
with local `$ref` pointers, circular schemas, server variables, required and
optional parameters, security schemes, unquoted integer YAML response keys,
and unsupported HTTP methods (`OPTIONS` / `TRACE`).
