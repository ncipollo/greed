use crate::server::routes::{route_infos, RouteInfo};
use axum::Json;
use serde::Serialize;

/// Response for `GET /routes`: `{ "routes": [ { method, path, description, request?, response? } ] }`.
#[derive(Debug, PartialEq, Serialize)]
pub struct RoutesResponse {
    pub routes: Vec<RouteInfo>,
}

pub async fn routes_handler() -> Json<RoutesResponse> {
    Json(RoutesResponse {
        routes: route_infos(),
    })
}

#[cfg(test)]
mod test {
    use crate::server::handlers::routes::routes_handler;
    use crate::server::routes::route_infos;

    #[tokio::test]
    async fn routes_handler_lists_every_route_including_itself() {
        let response = routes_handler().await.0;
        assert_eq!(response.routes, route_infos());
        assert!(response
            .routes
            .iter()
            .any(|route| route.method == "GET" && route.path == "/routes"));
    }

    #[tokio::test]
    async fn routes_carry_example_bodies_for_the_job_endpoints() {
        let value = serde_json::to_value(routes_handler().await.0).unwrap();
        let route = |method: &str, path: &str| {
            value["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["method"] == method && r["path"] == path)
                .unwrap()
                .clone()
        };

        assert!(route("POST", "/backtest")["request"]["config"].is_object());
        assert!(route("POST", "/backfill")["request"]["config"].is_object());
        assert!(route("POST", "/backtest")["response"]["backtest"]["job_id"].is_string());
        assert!(route("GET", "/jobs/{id}")["response"].is_array());
        // Routes without an example leave the fields out entirely.
        assert!(route("GET", "/ping").get("request").is_none());
        assert!(route("GET", "/ping").get("response").is_none());
    }
}
