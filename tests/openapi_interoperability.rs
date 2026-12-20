use std::{
    fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Duration,
};

use pakpos::{
    collections::{CollectionRequest, CollectionSummary},
    interchange::{
        self, ExportFormat, ImportOptions, ImportSourceContext, SpecFormat, TextEncoding,
    },
    models::{KeyValue, Method, MultipartField, MultipartValue, Request, RequestBody},
    net,
};
use serde_json::Value;
use tokio::sync::oneshot;

fn fixture_directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/openapi")
}

fn read_fixture(name: &str) -> String {
    fs::read_to_string(fixture_directory().join(name)).expect("fixture should be readable")
}

fn assert_valid_openapi_30_schema(document: &Value) {
    let schema: Value = serde_json::from_str(&read_fixture("openapi-3.0-schema.json"))
        .expect("OpenAPI 3.0 schema should be valid JSON");
    let validator = jsonschema::draft4::options()
        .offline()
        .build(&schema)
        .expect("official OpenAPI 3.0 schema should compile offline");
    let errors: Vec<String> = validator
        .iter_errors(document)
        .map(|error| error.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "export did not satisfy the official OpenAPI 3.0 schema:\n{}",
        errors.join("\n")
    );

    let mut invalid = document.clone();
    invalid
        .as_object_mut()
        .expect("export root should be an object")
        .remove("info");
    assert!(
        !validator.is_valid(&invalid),
        "OpenAPI 3.0 validator must reject missing info"
    );
}

fn assert_valid_openapi_31_schema(document: &Value) {
    let schema: Value = serde_json::from_str(&read_fixture("openapi-3.1-schema.json"))
        .expect("OpenAPI 3.1 schema should be valid JSON");
    let validator = jsonschema::draft202012::options()
        .offline()
        .build(&schema)
        .expect("official OpenAPI 3.1 schema should compile offline");
    let errors: Vec<String> = validator
        .iter_errors(document)
        .map(|error| error.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "export did not satisfy the official OpenAPI 3.1 schema:\n{}",
        errors.join("\n")
    );

    let mut invalid = document.clone();
    invalid
        .as_object_mut()
        .expect("export root should be an object")
        .remove("info");
    assert!(
        !validator.is_valid(&invalid),
        "OpenAPI 3.1 validator must reject missing info"
    );
}

#[test]
fn imports_swagger_20_yaml_fixture_accurately() {
    let yaml = read_fixture("representative-swagger-2.0.yaml");
    let parsed = interchange::inspect_spec(&yaml, ImportSourceContext::Pasted)
        .expect("Swagger 2.0 YAML should inspect");

    assert_eq!(parsed.preview().format, SpecFormat::Swagger20);
    assert_eq!(parsed.preview().encoding, TextEncoding::Yaml);
    assert_eq!(parsed.preview().request_count, 3);
    assert_eq!(parsed.preview().skipped_method_count, 1);
    assert_eq!(parsed.preview().servers.len(), 2);
    assert_eq!(parsed.preview().default_base_url, "http://127.0.0.1:1/v2");

    let imported = interchange::convert_parsed_spec(&parsed, &ImportOptions::default())
        .expect("Swagger 2.0 YAML should import");
    assert_eq!(imported.collection.summary.name, "Swagger Petstore Fixture");
    assert_eq!(imported.collection.requests.len(), 3);

    let fetch = &imported.collection.requests[0];
    assert_eq!(fetch.summary.name, "Fetch Pet");
    assert_eq!(fetch.request.method, Method::GET);
    assert_eq!(fetch.request.url, "http://127.0.0.1:1/v2/pets/7");
    assert_eq!(
        fetch.request.params,
        vec![
            KeyValue::enabled("format", "compact"),
            KeyValue {
                enabled: false,
                name: "includeOwner".to_owned(),
                value: String::new(),
            },
        ]
    );
    assert_eq!(
        fetch.request.headers,
        vec![
            KeyValue::enabled("X-Trace", "trace-1"),
            KeyValue {
                enabled: false,
                name: "X-Optional".to_owned(),
                value: "opt-1".to_owned(),
            },
            KeyValue::enabled("X-Api-Key", "<api-key>"),
        ]
    );

    let create = &imported.collection.requests[1];
    assert_eq!(create.summary.name, "createPet");
    let RequestBody::Json(create_body) = &create.request.body else {
        panic!("expected JSON body for Swagger 2.0 body param");
    };
    let parsed_body: Value = serde_json::from_str(create_body).unwrap();
    assert!(
        parsed_body.get("id").is_none(),
        "readOnly property should be omitted"
    );
    assert_eq!(parsed_body["name"], "Mochi");
    assert_eq!(parsed_body["tags"][0], "cat");

    let form = &imported.collection.requests[2];
    assert_eq!(
        form.request.body,
        RequestBody::FormUrlEncoded(vec![
            KeyValue::enabled("nickname", "Mochi"),
            KeyValue {
                enabled: false,
                name: "note".to_owned(),
                value: "sleepy".to_owned(),
            },
        ])
    );
}

#[test]
fn imports_openapi_30_yaml_fixture_with_allof_variables_and_refs() {
    let yaml = read_fixture("representative-openapi-3.0.yaml");
    let parsed = interchange::inspect_spec(&yaml, ImportSourceContext::Pasted)
        .expect("OpenAPI 3.0 YAML should inspect");

    assert_eq!(parsed.preview().format, SpecFormat::OpenApi30);
    assert_eq!(parsed.preview().encoding, TextEncoding::Yaml);
    assert_eq!(parsed.preview().request_count, 2);
    assert_eq!(parsed.preview().skipped_method_count, 1);
    assert_eq!(parsed.preview().servers.len(), 2);
    assert_eq!(
        parsed.preview().default_base_url,
        "http://127.0.0.1:1/{{stage}}"
    );
    assert_eq!(parsed.preview().variable_count, 1);

    let imported = interchange::convert_parsed_spec(&parsed, &ImportOptions::default())
        .expect("OpenAPI 3.0 YAML should import");
    assert_eq!(
        imported.collection.variables,
        vec![pakpos::variables::CollectionVariable::enabled(
            "stage", "v1"
        )]
    );
    let create = &imported.collection.requests[0];
    assert_eq!(create.request.url, "http://127.0.0.1:1/{{stage}}/orders");
    assert_eq!(
        create.request.headers,
        vec![
            KeyValue::enabled("X-Trace", "oas30-trace"),
            KeyValue {
                enabled: false,
                name: "X-Debug".to_owned(),
                value: "true".to_owned(),
            },
            KeyValue::enabled("Authorization", "Bearer <token>"),
        ]
    );
    let RequestBody::Json(body) = &create.request.body else {
        panic!("expected JSON body");
    };
    let val: Value = serde_json::from_str(body).unwrap();
    assert_eq!(val["currency"], "USD");
    assert_eq!(val["amount"], 42);
    assert!(val.get("createdAt").is_none());

    let xml = &imported.collection.requests[1];
    assert_eq!(
        xml.request.body,
        RequestBody::Xml("<order><id>99</id></order>".to_owned())
    );
}

#[test]
fn exported_openapi_30_and_31_validate_against_official_schemas_in_json_and_yaml() {
    let yaml = read_fixture("representative-openapi-3.1.yaml");
    let imported = interchange::import_spec(
        &yaml,
        ImportSourceContext::Pasted,
        &ImportOptions::default(),
    )
    .expect("OpenAPI 3.1 fixture should import");

    for (format, encoding) in [
        (ExportFormat::OpenApi30, TextEncoding::Json),
        (ExportFormat::OpenApi30, TextEncoding::Yaml),
        (ExportFormat::OpenApi31, TextEncoding::Json),
        (ExportFormat::OpenApi31, TextEncoding::Yaml),
    ] {
        let opts = interchange::ExportOptions {
            format,
            encoding,
            include_secrets: false,
        };
        let exported = interchange::export_collection(
            &imported.collection.summary,
            &imported.collection.folders,
            &imported.collection.requests,
            &imported.collection.variables,
            opts,
            &fixture_directory(),
        )
        .expect("export should succeed");
        assert_eq!(exported.warnings, Vec::<String>::new());

        let (parsed_doc, detected_encoding) =
            interchange::parse_document(&exported.content).expect("exported doc should parse");
        assert_eq!(detected_encoding, encoding);

        match format {
            ExportFormat::OpenApi30 => assert_valid_openapi_30_schema(&parsed_doc),
            ExportFormat::OpenApi31 => assert_valid_openapi_31_schema(&parsed_doc),
            ExportFormat::PostmanV21 => {
                unreachable!("loop only iterates over OpenAPI export formats")
            }
        }

        let round_tripped = interchange::import_spec(
            &exported.content,
            ImportSourceContext::Pasted,
            &ImportOptions::default(),
        )
        .expect("exported OpenAPI document should re-import cleanly");
        assert_eq!(
            round_tripped.collection.requests.len(),
            imported.collection.requests.len()
        );
        assert_eq!(
            round_tripped.collection.requests[0].request.url,
            imported.collection.requests[0].request.url
        );
        assert_eq!(
            round_tripped.collection.requests[0].request.params,
            imported.collection.requests[0].request.params
        );
        assert_eq!(
            round_tripped.collection.requests[0].request.headers,
            imported.collection.requests[0].request.headers
        );
        assert_eq!(
            round_tripped.collection.requests[2].request.body,
            imported.collection.requests[2].request.body
        );
        assert_eq!(
            round_tripped.collection.requests[3].request.body,
            RequestBody::Multipart(vec![
                MultipartField::text("label", "avatar"),
                MultipartField::file("asset", PathBuf::new()),
            ])
        );
        assert_eq!(
            round_tripped.collection.requests[4].request.body,
            RequestBody::Text("hello plain text".to_owned())
        );
    }
}

#[test]
fn duplicate_operations_warn_and_still_satisfy_official_openapi_schemas() {
    let collection = CollectionSummary::new("Duplicate Routes");
    let requests = vec![
        CollectionRequest::new(
            collection.id,
            "Active Users",
            0,
            Arc::new(Request {
                method: Method::GET,
                url: "https://api.example.test/users/{userId}?status=active&tag=a&tag=b".to_owned(),
                params: vec![KeyValue {
                    enabled: false,
                    name: "includeDeleted".to_owned(),
                    value: "true".to_owned(),
                }],
                headers: vec![
                    KeyValue::enabled("X-Key", "first"),
                    KeyValue::enabled("X-Key", "second"),
                ],
                body: RequestBody::None,
            }),
        ),
        CollectionRequest::new(
            collection.id,
            "Archived Users",
            1,
            Arc::new(Request {
                method: Method::GET,
                url: "https://api.example.test/users/{userId}?status=archived".to_owned(),
                params: Vec::new(),
                headers: Vec::new(),
                body: RequestBody::None,
            }),
        ),
        CollectionRequest::new(
            collection.id,
            "Upload Avatar",
            2,
            Arc::new(Request {
                method: Method::POST,
                url: "https://uploads.example.test/avatars".to_owned(),
                params: Vec::new(),
                headers: Vec::new(),
                body: RequestBody::Multipart(vec![
                    MultipartField::text("caption", "pic"),
                    MultipartField {
                        enabled: false,
                        name: "raw".to_owned(),
                        value: MultipartValue::File(PathBuf::from("/secret/local/file.png")),
                    },
                ]),
            }),
        ),
    ];

    for format in [ExportFormat::OpenApi30, ExportFormat::OpenApi31] {
        let exported = interchange::export_collection(
            &collection,
            &[],
            &requests,
            &[],
            interchange::ExportOptions {
                format,
                encoding: TextEncoding::Json,
                include_secrets: false,
            },
            &fixture_directory(),
        )
        .expect("export should succeed");
        assert_eq!(exported.warnings.len(), 1);
        assert!(!exported.content.contains("/secret/local/file.png"));

        let doc: Value = serde_json::from_str(&exported.content).unwrap();
        match format {
            ExportFormat::OpenApi30 => assert_valid_openapi_30_schema(&doc),
            ExportFormat::OpenApi31 => assert_valid_openapi_31_schema(&doc),
            ExportFormat::PostmanV21 => {
                unreachable!("loop only iterates over OpenAPI export formats")
            }
        }
    }
}

fn read_http_request(mut stream: &TcpStream) -> Vec<u8> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout should be configurable");
    let mut request = Vec::new();
    let mut expected_length = None;
    let mut buffer = [0_u8; 4096];
    loop {
        let read = stream
            .read(&mut buffer)
            .expect("request should be readable");
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);
        if expected_length.is_none()
            && let Some(header_end) = request.windows(4).position(|part| part == b"\r\n\r\n")
        {
            let headers = String::from_utf8_lossy(&request[..header_end]);
            let body_length = headers.lines().find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length: ")
                    .and_then(|value| value.parse::<usize>().ok())
            });
            expected_length = body_length.map(|length| (header_end + 4, length));
        }
        if expected_length.is_some_and(|(body_start, length)| request.len() >= body_start + length)
        {
            break;
        }
    }
    request
}

fn start_server(
    request_count: usize,
) -> (
    SocketAddr,
    mpsc::Receiver<Vec<u8>>,
    std::thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener should bind");
    let address = listener
        .local_addr()
        .expect("listener should have an address");
    let (sender, receiver) = mpsc::channel();
    let server = std::thread::spawn(move || {
        for _ in 0..request_count {
            let (mut stream, _) = listener.accept().expect("request should connect");
            let request = read_http_request(&stream);
            sender.send(request).expect("request should be captured");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .expect("response should be writable");
        }
    });
    (address, receiver, server)
}

fn target_server(mut request: Request, address: SocketAddr) -> Request {
    request.url = request
        .url
        .replacen("http://127.0.0.1:1", &format!("http://{address}"), 1);
    request
}

async fn send(request: Request) {
    let (_cancel_sender, cancel_receiver) = oneshot::channel();
    let response = net::execute(request, cancel_receiver)
        .await
        .expect("fixture request should succeed");
    assert_eq!(response.status, 200);
}

#[tokio::test]
async fn openapi_imported_and_round_tripped_requests_match_on_the_wire() {
    let yaml = read_fixture("representative-openapi-3.1.yaml");
    let imported = interchange::import_spec(
        &yaml,
        ImportSourceContext::Pasted,
        &ImportOptions::default(),
    )
    .expect("OpenAPI 3.1 YAML should import");
    let exported = interchange::export_collection(
        &imported.collection.summary,
        &imported.collection.folders,
        &imported.collection.requests,
        &imported.collection.variables,
        interchange::ExportOptions {
            format: ExportFormat::OpenApi31,
            encoding: TextEncoding::Yaml,
            include_secrets: false,
        },
        &fixture_directory(),
    )
    .expect("export to OpenAPI 3.1 YAML should succeed");
    let round_tripped = interchange::import_spec(
        &exported.content,
        ImportSourceContext::Pasted,
        &ImportOptions::default(),
    )
    .expect("re-import from OpenAPI 3.1 YAML should succeed");

    let (address, requests, server) = start_server(4);
    send(target_server(
        imported.collection.requests[0].request.as_ref().clone(),
        address,
    ))
    .await;
    send(target_server(
        round_tripped.collection.requests[0]
            .request
            .as_ref()
            .clone(),
        address,
    ))
    .await;
    send(target_server(
        imported.collection.requests[2].request.as_ref().clone(),
        address,
    ))
    .await;
    send(target_server(
        round_tripped.collection.requests[2]
            .request
            .as_ref()
            .clone(),
        address,
    ))
    .await;

    let captured: Vec<String> = (0..4)
        .map(|_| {
            String::from_utf8_lossy(
                &requests
                    .recv_timeout(Duration::from_secs(5))
                    .expect("server should capture every request"),
            )
            .into_owned()
        })
        .collect();
    server.join().expect("server should stop cleanly");

    for wire in [&captured[0], &captured[1]] {
        assert!(wire.starts_with("POST /echo/json?tag=one HTTP/1.1\r\n"));
        assert!(wire.contains("x-trace: active-trace\r\n"));
        assert!(!wire.contains("x-optional:"));
        assert!(wire.contains("authorization: Bearer <token>\r\n"));
        assert!(wire.contains("content-type: application/json\r\n"));
        assert!(wire.contains("\"message\": \"hello\""));
    }

    for wire in [&captured[2], &captured[3]] {
        assert!(wire.starts_with("POST /echo/form HTTP/1.1\r\n"));
        assert!(wire.contains("content-type: application/x-www-form-urlencoded\r\n"));
        assert!(wire.ends_with("name=Pakpos"));
    }
}

#[test]
fn tagged_swagger_and_openapi_specs_preserve_folders_and_validate_schemas() {
    let swagger_yaml = r"
swagger: '2.0'
info:
  title: Tagged Petstore
  version: 1.0.0
host: api.petstore.test
schemes:
  - https
tags:
  - name: Users
  - name: Pets
  - name: Unused
paths:
  /pets:
    get:
      tags: [Pets]
      summary: List Pets
      responses:
        200:
          description: OK
  /users:
    get:
      tags: [Users]
      summary: List Users
      responses:
        200:
          description: OK
  /status:
    get:
      summary: Health Check
      responses:
        200:
          description: OK
";

    let parsed = interchange::inspect_spec(swagger_yaml, ImportSourceContext::Pasted)
        .expect("tagged Swagger 2.0 should inspect");
    assert_eq!(parsed.preview().folder_count, 2);
    assert_eq!(parsed.preview().request_count, 3);

    let imported = interchange::convert_parsed_spec(&parsed, &ImportOptions::default())
        .expect("tagged Swagger 2.0 should import");
    assert_eq!(
        imported
            .collection
            .folders
            .iter()
            .map(|folder| folder.name.as_str())
            .collect::<Vec<_>>(),
        ["Users", "Pets"]
    );

    for (format, encoding) in [
        (ExportFormat::OpenApi30, TextEncoding::Json),
        (ExportFormat::OpenApi30, TextEncoding::Yaml),
        (ExportFormat::OpenApi31, TextEncoding::Json),
        (ExportFormat::OpenApi31, TextEncoding::Yaml),
    ] {
        assert_tagged_export_round_trip(&imported, format, encoding);
    }
}

fn assert_tagged_export_round_trip(
    imported: &interchange::ImportOutcome,
    format: ExportFormat,
    encoding: TextEncoding,
) {
    let opts = interchange::ExportOptions {
        format,
        encoding,
        include_secrets: false,
    };
    let exported = interchange::export_collection(
        &imported.collection.summary,
        &imported.collection.folders,
        &imported.collection.requests,
        &imported.collection.variables,
        opts,
        &fixture_directory(),
    )
    .expect("tagged export should succeed");
    let (doc, _) =
        interchange::parse_document(&exported.content).expect("exported doc should parse");
    match format {
        ExportFormat::OpenApi30 => assert_valid_openapi_30_schema(&doc),
        ExportFormat::OpenApi31 => assert_valid_openapi_31_schema(&doc),
        ExportFormat::PostmanV21 => unreachable!(),
    }

    let round_tripped = interchange::import_spec(
        &exported.content,
        ImportSourceContext::Pasted,
        &ImportOptions::default(),
    )
    .expect("exported tagged spec should re-import");
    assert_eq!(
        round_tripped
            .collection
            .folders
            .iter()
            .map(|folder| folder.name.as_str())
            .collect::<Vec<_>>(),
        ["Users", "Pets"]
    );
    let users_id = round_tripped.collection.folders[0].id;
    let pets_id = round_tripped.collection.folders[1].id;
    let by_name: std::collections::HashMap<&str, Option<uuid::Uuid>> = round_tripped
        .collection
        .requests
        .iter()
        .map(|req| (req.summary.name.as_str(), req.summary.folder_id))
        .collect();
    assert_eq!(by_name["List Users"], Some(users_id));
    assert_eq!(by_name["List Pets"], Some(pets_id));
    assert_eq!(by_name["Health Check"], None);
}

#[test]
fn exports_openapi_30_and_31_resolving_variables_and_preserving_secrets_by_default() {
    use pakpos::{
        collections::{CollectionRequest, CollectionSummary},
        models::RequestBody,
        variables::CollectionVariable,
    };

    let collection = CollectionSummary::new("Var Export API");
    let vars = vec![
        CollectionVariable::enabled("host", "api.example.test"),
        CollectionVariable::secret("token", "top-secret"),
    ];
    let requests = vec![CollectionRequest::new(
        collection.id,
        "Fetch",
        0,
        std::sync::Arc::new(pakpos::models::Request {
            method: Method::GET,
            url: "https://{{host}}/items".to_owned(),
            params: Vec::new(),
            headers: vec![KeyValue::enabled("Authorization", "Bearer {{token}}")],
            body: RequestBody::None,
        }),
    )];

    for format in [ExportFormat::OpenApi30, ExportFormat::OpenApi31] {
        let redacted = interchange::export_collection(
            &collection,
            &[],
            &requests,
            &vars,
            interchange::ExportOptions {
                format,
                encoding: TextEncoding::Json,
                include_secrets: false,
            },
            &fixture_directory(),
        )
        .expect("redacted OpenAPI export should succeed");
        assert!(redacted.content.contains("https://api.example.test"));
        assert!(redacted.content.contains("{{token}}"));
        assert!(!redacted.content.contains("top-secret"));
        assert!(
            redacted
                .warnings
                .iter()
                .any(|w| w.contains("OpenAPI does not store collection variables"))
        );
        let doc: Value = serde_json::from_str(&redacted.content).unwrap();
        match format {
            ExportFormat::OpenApi30 => assert_valid_openapi_30_schema(&doc),
            ExportFormat::OpenApi31 => assert_valid_openapi_31_schema(&doc),
            ExportFormat::PostmanV21 => unreachable!(),
        }

        let expanded = interchange::export_collection(
            &collection,
            &[],
            &requests,
            &vars,
            interchange::ExportOptions {
                format,
                encoding: TextEncoding::Json,
                include_secrets: true,
            },
            &fixture_directory(),
        )
        .expect("expanded OpenAPI export should succeed");
        assert!(expanded.content.contains("top-secret"));
        let doc: Value = serde_json::from_str(&expanded.content).unwrap();
        match format {
            ExportFormat::OpenApi30 => assert_valid_openapi_30_schema(&doc),
            ExportFormat::OpenApi31 => assert_valid_openapi_31_schema(&doc),
            ExportFormat::PostmanV21 => unreachable!(),
        }
    }
}
