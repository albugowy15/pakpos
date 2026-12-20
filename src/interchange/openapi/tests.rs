use std::{collections::HashMap, path::PathBuf, sync::Arc};

use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

use crate::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary},
    models::{KeyValue, Method, MultipartField, MultipartValue, Request, RequestBody},
    variables::CollectionVariable,
};

use super::*;

fn swagger_20_petstore_fixture() -> Value {
    json!({
        "swagger": "2.0",
        "info": { "title": "Legacy Petstore", "version": "1.0" },
        "host": "pets.example.com",
        "basePath": "/v2",
        "schemes": ["https", "http"],
        "consumes": ["application/json"],
        "securityDefinitions": {
            "api_key": { "type": "apiKey", "name": "X-API-Key", "in": "header" }
        },
        "definitions": {
            "Pet": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "readOnly": true },
                    "name": { "type": "string", "example": "Milo" },
                    "vaccinated": { "type": "boolean", "default": true }
                }
            }
        },
        "paths": {
            "/pets/{petId}": {
                "parameters": [
                    { "name": "petId", "in": "path", "required": true, "type": "string", "x-example": "42" }
                ],
                "get": {
                    "summary": "Get pet",
                    "parameters": [
                        { "name": "expand", "in": "query", "required": true, "type": "string", "default": "owner" },
                        { "name": "debug", "in": "query", "required": false, "type": "boolean" },
                        { "name": "X-Trace", "in": "header", "required": false, "type": "string", "default": "abc" },
                        { "name": "X-Required", "in": "header", "required": true, "type": "string", "default": "yes" }
                    ],
                    "security": [{ "api_key": [] }],
                    "responses": { "200": { "description": "OK" } }
                },
                "options": {
                    "summary": "Preflight",
                    "responses": { "204": { "description": "No Content" } }
                }
            },
            "/pets": {
                "post": {
                    "operationId": "createPet",
                    "parameters": [
                        { "name": "body", "in": "body", "schema": { "$ref": "#/definitions/Pet" } }
                    ],
                    "responses": { "201": { "description": "Created" } }
                }
            },
            "/pets/upload": {
                "post": {
                    "summary": "Upload photo",
                    "consumes": ["multipart/form-data"],
                    "parameters": [
                        { "name": "caption", "in": "formData", "type": "string", "required": true, "default": "cute" },
                        { "name": "file", "in": "formData", "type": "file", "required": true },
                        { "name": "note", "in": "formData", "type": "string", "required": false }
                    ],
                    "responses": { "200": { "description": "OK" } }
                }
            }
        }
    })
}

#[test]
fn imports_swagger_20_with_refs_params_auth_and_bodies() {
    let doc = swagger_20_petstore_fixture();

    let inspection = inspect_document(&doc, None).unwrap();
    assert_eq!(inspection.version, OpenApiVersion::Swagger20);
    assert_eq!(inspection.title, "Legacy Petstore");
    assert_eq!(inspection.request_count, 3);
    assert_eq!(inspection.skipped_method_count, 1);
    assert_eq!(inspection.servers.len(), 2);
    assert_eq!(inspection.default_base_url, "https://pets.example.com/v2");

    let imported = import_document(&doc, None, &OpenApiImportOptions::default()).unwrap();
    assert_eq!(imported.collection.summary.name, "Legacy Petstore");
    assert_eq!(imported.collection.requests.len(), 3);

    let get_pet = &imported.collection.requests[0];
    assert_eq!(get_pet.summary.name, "Get pet");
    assert_eq!(get_pet.request.url, "https://pets.example.com/v2/pets/42");
    assert_eq!(
        get_pet.request.params,
        vec![
            KeyValue::enabled("expand", "owner"),
            KeyValue {
                enabled: false,
                name: "debug".to_owned(),
                value: String::new(),
            },
        ]
    );
    assert_eq!(
        get_pet.request.headers,
        vec![
            KeyValue {
                enabled: false,
                name: "X-Trace".to_owned(),
                value: "abc".to_owned(),
            },
            KeyValue::enabled("X-Required", "yes"),
            KeyValue::enabled("X-API-Key", "<api-key>"),
        ]
    );

    let create_pet = &imported.collection.requests[1];
    assert_eq!(create_pet.summary.name, "createPet");
    assert_eq!(create_pet.request.method, Method::POST);
    assert_eq!(
        create_pet.request.body,
        RequestBody::Json("{\n  \"name\": \"Milo\",\n  \"vaccinated\": true\n}".to_owned())
    );

    let upload = &imported.collection.requests[2];
    assert_eq!(
        upload.request.body,
        RequestBody::Multipart(vec![
            MultipartField::text("caption", "cute"),
            MultipartField::file("file", PathBuf::new()),
            MultipartField {
                enabled: false,
                name: "note".to_owned(),
                value: MultipartValue::Text("string".to_owned()),
            },
        ])
    );
}

#[test]
fn imports_openapi_31_type_arrays_cycles_and_relative_origin_resolution() {
    let doc = json!({
        "openapi": "3.1.0",
        "info": { "title": "Modern API", "version": "3.1" },
        "servers": [{ "url": "/api/{env}", "variables": { "env": { "default": "v3" } } }],
        "components": {
            "schemas": {
                "Node": {
                    "type": "object",
                    "properties": {
                        "label": { "type": ["string", "null"], "examples": ["root"] },
                        "child": { "$ref": "#/components/schemas/Node" }
                    }
                }
            }
        },
        "paths": {
            "/nodes": {
                "post": {
                    "summary": "Create node",
                    "requestBody": {
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/Node" }
                            }
                        }
                    }
                }
            }
        }
    });

    let origin = Url::parse("https://api.acme.test/docs/openapi.json").unwrap();
    let imported = import_document(&doc, Some(&origin), &OpenApiImportOptions::default()).unwrap();
    assert_eq!(
        imported.collection.requests[0].request.url,
        "https://api.acme.test/api/{{env}}/nodes"
    );
    assert_eq!(
        imported.collection.variables,
        vec![CollectionVariable::enabled("env", "v3")]
    );
    assert_eq!(
        imported.collection.requests[0].request.body,
        RequestBody::Json("{\n  \"label\": \"root\",\n  \"child\": null\n}".to_owned())
    );
}

fn sample_orders_requests(collection_id: uuid::Uuid) -> Vec<CollectionRequest> {
    vec![
        CollectionRequest::new(
            collection_id,
            "Get Order",
            0,
            Arc::new(Request {
                method: Method::GET,
                url: "https://api.orders.test/orders/{orderId}?expand=items".to_owned(),
                params: vec![KeyValue {
                    enabled: false,
                    name: "verbose".to_owned(),
                    value: "true".to_owned(),
                }],
                headers: vec![
                    KeyValue::enabled("Authorization", "Bearer secret"),
                    KeyValue {
                        enabled: false,
                        name: "X-Debug".to_owned(),
                        value: "1".to_owned(),
                    },
                ],
                body: RequestBody::None,
            }),
        ),
        CollectionRequest::new(
            collection_id,
            "Duplicate Get Order",
            1,
            Arc::new(Request {
                method: Method::GET,
                url: "https://api.orders.test/orders/{orderId}?expand=customer".to_owned(),
                params: Vec::new(),
                headers: Vec::new(),
                body: RequestBody::None,
            }),
        ),
        CollectionRequest::new(
            collection_id,
            "Upload Receipt",
            2,
            Arc::new(Request {
                method: Method::POST,
                url: "https://uploads.orders.test/receipts".to_owned(),
                params: Vec::new(),
                headers: Vec::new(),
                body: RequestBody::Multipart(vec![
                    MultipartField::text("note", "lunch"),
                    MultipartField::file("receipt", "/home/alice/private/secret.pdf"),
                ]),
            }),
        ),
    ]
}

#[test]
fn export_and_reimport_round_trips_distinct_operations_and_warns_on_duplicates() {
    let collection = CollectionSummary::new("Orders API");
    let requests = sample_orders_requests(collection.id);

    let exported = export_document(
        &collection,
        &[],
        &requests,
        &[],
        false,
        OpenApiExportVersion::V31,
    );
    assert_eq!(exported.warnings.len(), 1);
    assert!(exported.warnings[0].contains("Duplicate Get Order"));
    let serialized = serde_json::to_string(&exported.value).unwrap();
    assert!(
        !serialized.contains("/home/alice/private/secret.pdf"),
        "OpenAPI export must not leak local filesystem paths"
    );

    let reimported =
        import_document(&exported.value, None, &OpenApiImportOptions::default()).unwrap();
    assert_eq!(reimported.collection.requests.len(), 2);
    assert_eq!(
        reimported.collection.requests[0].request.url,
        "https://api.orders.test/orders/{orderId}"
    );
    assert_eq!(
        reimported.collection.requests[0].request.params,
        vec![
            KeyValue::enabled("expand", "items"),
            KeyValue {
                enabled: false,
                name: "verbose".to_owned(),
                value: "true".to_owned(),
            },
        ]
    );
    assert_eq!(
        reimported.collection.requests[0].request.headers,
        vec![
            KeyValue::enabled("Authorization", "Bearer secret"),
            KeyValue {
                enabled: false,
                name: "X-Debug".to_owned(),
                value: "1".to_owned(),
            },
        ]
    );
    assert_eq!(
        reimported.collection.requests[1].request.url,
        "https://uploads.orders.test/receipts"
    );
    assert_eq!(
        reimported.collection.requests[1].request.body,
        RequestBody::Multipart(vec![
            MultipartField::text("note", "lunch"),
            MultipartField::file("receipt", PathBuf::new()),
        ])
    );
}

#[test]
fn imports_swagger_20_and_openapi_tags_into_ordered_folders_skipping_unused_root_tags() {
    let swagger = json!({
        "swagger": "2.0",
        "info": { "title": "Petstore", "version": "1.0.0" },
        "host": "petstore.example.test",
        "schemes": ["https"],
        "tags": [
            { "name": "Unused" },
            { "name": "Users" },
            { "name": "Pets" }
        ],
        "paths": {
            "/health": {
                "get": { "summary": "Health" }
            },
            "/pets": {
                "get": { "tags": ["  ", "Pets", "Secondary"], "summary": "List pets" },
                "post": { "tags": ["Pets"], "summary": "Create pet" }
            },
            "/users": {
                "get": { "tags": ["Users"], "summary": "List users" }
            },
            "/billing": {
                "get": { "tags": ["Billing"], "summary": "List invoices" }
            }
        }
    });

    let inspection = inspect_document(&swagger, None).unwrap();
    assert_eq!(inspection.version, OpenApiVersion::Swagger20);
    assert_eq!(inspection.folder_count, 3);
    assert_eq!(inspection.request_count, 5);

    let imported = import_document(&swagger, None, &OpenApiImportOptions::default()).unwrap();
    let folder_names: Vec<&str> = imported
        .collection
        .folders
        .iter()
        .map(|folder| folder.name.as_str())
        .collect();
    // Root `tags` declaration order ("Users", "Pets"), skipping "Unused", then first-appearance ("Billing").
    assert_eq!(folder_names, ["Users", "Pets", "Billing"]);

    let users_id = imported.collection.folders[0].id;
    let pets_id = imported.collection.folders[1].id;
    let billing_id = imported.collection.folders[2].id;
    let by_name: HashMap<&str, (Option<Uuid>, u32)> = imported
        .collection
        .requests
        .iter()
        .map(|req| {
            (
                req.summary.name.as_str(),
                (req.summary.folder_id, req.summary.position),
            )
        })
        .collect();
    assert_eq!(by_name["Health"], (None, 0));
    assert_eq!(by_name["List pets"], (Some(pets_id), 0));
    assert_eq!(by_name["Create pet"], (Some(pets_id), 1));
    assert_eq!(by_name["List users"], (Some(users_id), 0));
    assert_eq!(by_name["List invoices"], (Some(billing_id), 0));
}

#[test]
fn exports_and_round_trips_folders_as_openapi_30_and_31_tags() {
    let collection = CollectionSummary::new("Tagged API");
    let auth = FolderSummary::new(collection.id, "Auth", 0);
    let empty = FolderSummary::new(collection.id, "Empty", 1);
    let users = FolderSummary::new(collection.id, "Users", 2);
    let requests = vec![
        CollectionRequest::new(
            collection.id,
            "Login",
            0,
            Arc::new(Request {
                method: Method::POST,
                url: "https://api.example.test/login".to_owned(),
                ..Request::default()
            }),
        )
        .with_folder(Some(auth.id)),
        CollectionRequest::new(
            collection.id,
            "Get User",
            0,
            Arc::new(Request {
                method: Method::GET,
                url: "https://api.example.test/users/1".to_owned(),
                ..Request::default()
            }),
        )
        .with_folder(Some(users.id)),
        CollectionRequest::new(
            collection.id,
            "Ping",
            0,
            Arc::new(Request {
                method: Method::GET,
                url: "https://api.example.test/ping".to_owned(),
                ..Request::default()
            }),
        ),
    ];

    for version in [OpenApiExportVersion::V30, OpenApiExportVersion::V31] {
        let exported = export_document(
            &collection,
            &[users.clone(), empty.clone(), auth.clone()],
            &requests,
            &[],
            false,
            version,
        );
        assert_eq!(
            exported.value["tags"],
            json!([{ "name": "Auth" }, { "name": "Users" }])
        );
        assert_eq!(
            exported.value["paths"]["/login"]["post"]["tags"],
            json!(["Auth"])
        );
        assert_eq!(
            exported.value["paths"]["/users/1"]["get"]["tags"],
            json!(["Users"])
        );
        assert!(
            exported.value["paths"]["/ping"]["get"]
                .get("tags")
                .is_none()
        );

        let reimported =
            import_document(&exported.value, None, &OpenApiImportOptions::default()).unwrap();
        assert_eq!(
            reimported
                .collection
                .folders
                .iter()
                .map(|folder| folder.name.as_str())
                .collect::<Vec<_>>(),
            ["Auth", "Users"]
        );
        let auth_id = reimported.collection.folders[0].id;
        let users_id = reimported.collection.folders[1].id;
        assert_eq!(
            reimported.collection.requests[0].summary.folder_id,
            Some(auth_id)
        );
        assert_eq!(
            reimported.collection.requests[1].summary.folder_id,
            Some(users_id)
        );
        assert_eq!(reimported.collection.requests[2].summary.folder_id, None);
    }
}
