//! GraphQL over gRPC service implementation

mod operation_guard;

#[cfg(test)]
mod tests;

use operation_guard::{GuardedSchema, OperationCheck, OperationGuard};

#[cfg(feature = "graphql-grpc")]
use async_graphql::parser::types::OperationType;
#[cfg(feature = "graphql-grpc")]
use async_graphql::{Schema, SchemaBuilder};
#[cfg(feature = "graphql-grpc")]
use reinhardt_grpc::proto::graphql::{
	GraphQlRequest, GraphQlResponse, SubscriptionEvent, graph_ql_service_server::GraphQlService,
};
#[cfg(feature = "graphql-grpc")]
use std::{pin::Pin, sync::Arc};
#[cfg(feature = "graphql-grpc")]
use tokio_stream::{Stream, StreamExt};
#[cfg(feature = "graphql-grpc")]
use tonic::{Request, Response, Status};

/// GraphQL service implementation for gRPC.
///
/// Build the schema with [`Self::schema_builder`] so operation checks run after
/// request preparation and document transformations, before any resolver runs.
/// Invalid documents, operation selections, and class mismatches return gRPC
/// `INVALID_ARGUMENT`. Subscriptions report these errors through their stream.
#[cfg(feature = "graphql-grpc")]
pub struct GraphQLGrpcService<Query, Mutation, Subscription> {
	schema: Arc<Schema<Query, Mutation, Subscription>>,
}

#[cfg(feature = "graphql-grpc")]
impl<Query, Mutation, Subscription> GraphQLGrpcService<Query, Mutation, Subscription>
where
	Query: async_graphql::ObjectType + 'static,
	Mutation: async_graphql::ObjectType + 'static,
	Subscription: async_graphql::SubscriptionType + 'static,
{
	/// Create a new GraphQL gRPC service.
	///
	/// # Panics
	///
	/// Panics if the schema was not created with [`Self::schema_builder`] (or the
	/// built-in `create_schema` helpers with `graphql-grpc` enabled). A completed
	/// schema cannot be retrofitted with the operation guard.
	pub fn new(schema: Schema<Query, Mutation, Subscription>) -> Self {
		assert!(
			schema.data::<GuardedSchema>().is_some(),
			"GraphQLGrpcService requires a schema built with GraphQLGrpcService::schema_builder"
		);
		Self {
			schema: Arc::new(schema),
		}
	}

	/// Build a schema with transport validation surrounding all user extensions.
	///
	/// Replace `Schema::build` with this method and keep subsequent builder calls.
	/// The finished schema can be shared with HTTP handlers; ordinary requests are
	/// unaffected by the gRPC operation constraint.
	///
	/// ```
	/// use async_graphql::{EmptyMutation, EmptySubscription, Object};
	/// use reinhardt_graphql::GraphQLGrpcService;
	/// struct Query;
	/// #[Object]
	/// impl Query {
	///     async fn value(&self) -> i32 { 7 }
	/// }
	/// let schema = GraphQLGrpcService::schema_builder(Query, EmptyMutation, EmptySubscription)
	///     .limit_depth(10)
	///     .finish();
	/// let service = GraphQLGrpcService::new(schema);
	/// ```
	pub fn schema_builder(
		query: Query,
		mutation: Mutation,
		subscription: Subscription,
	) -> SchemaBuilder<Query, Mutation, Subscription> {
		Schema::build(query, mutation, subscription)
			.extension(OperationGuard)
			.data(GuardedSchema)
	}

	/// Convert the request without parsing ahead of schema preparation hooks.
	fn convert_request(
		req: GraphQlRequest,
		expected: OperationType,
	) -> (async_graphql::Request, Arc<OperationCheck>) {
		let check = OperationCheck::new(expected);
		let mut gql_req = async_graphql::Request::new(req.query).data(Arc::clone(&check));

		// Add variables if present
		if let Some(variables) = req.variables
			&& !variables.is_empty()
			&& let Ok(vars) = serde_json::from_str::<serde_json::Value>(&variables)
		{
			gql_req = gql_req.variables(async_graphql::Variables::from_json(vars));
		}

		// Add operation name if present
		if let Some(operation_name) = req.operation_name
			&& !operation_name.is_empty()
		{
			gql_req = gql_req.operation_name(operation_name);
		}

		(gql_req, check)
	}

	/// Convert async-graphql response to gRPC response
	fn convert_response(resp: async_graphql::Response) -> GraphQlResponse {
		// Convert data to JSON string
		let data = if matches!(resp.data, async_graphql::Value::Null) {
			None
		} else {
			Some(resp.data.to_string())
		};

		let mut grpc_resp = GraphQlResponse {
			data,
			..Default::default()
		};

		// Convert errors
		if !resp.errors.is_empty() {
			grpc_resp.errors = resp
				.errors
				.into_iter()
				.map(|err| {
					// Convert locations
					let locations = err
						.locations
						.into_iter()
						.map(|loc| reinhardt_grpc::proto::graphql::GraphQlLocation {
							line: loc.line as i32,
							column: loc.column as i32,
						})
						.collect();

					// Convert path
					let path = err
						.path
						.into_iter()
						.map(|segment| {
							let seg = match segment {
								async_graphql::PathSegment::Field(f) => {
									reinhardt_grpc::proto::graphql::path_segment::Segment::Field(
										f.to_string(),
									)
								}
								async_graphql::PathSegment::Index(i) => {
									reinhardt_grpc::proto::graphql::path_segment::Segment::Index(
										i as i32,
									)
								}
							};
							reinhardt_grpc::proto::graphql::PathSegment { segment: Some(seg) }
						})
						.collect();

					// Convert extensions
					let extensions = if err.extensions.is_some()
						&& let Ok(ext_str) = serde_json::to_string(&err.extensions)
					{
						Some(ext_str)
					} else {
						None
					};

					reinhardt_grpc::proto::graphql::GraphQlError {
						message: err.message,
						locations,
						path,
						extensions,
					}
				})
				.collect();
		}

		// Convert extensions
		if !resp.extensions.is_empty()
			&& let Ok(ext_str) = serde_json::to_string(&resp.extensions)
		{
			grpc_resp.extensions = Some(ext_str);
		}

		grpc_resp
	}
}

#[cfg(feature = "graphql-grpc")]
#[allow(clippy::type_complexity)] // Erased 'static future type matches tonic::async_trait's expanded GraphQlService return type without lifetime bounds.
fn execute_unary_graphql<Query, Mutation, Subscription>(
	schema: Arc<Schema<Query, Mutation, Subscription>>,
	request: Request<GraphQlRequest>,
	expected: OperationType,
) -> Pin<
	Box<
		dyn std::future::Future<Output = Result<Response<GraphQlResponse>, Status>>
			+ Send
			+ 'static,
	>,
>
where
	Query: async_graphql::ObjectType + 'static,
	Mutation: async_graphql::ObjectType + 'static,
	Subscription: async_graphql::SubscriptionType + 'static,
{
	Box::pin(async move {
		let req = request.into_inner();
		let (gql_req, check) =
			GraphQLGrpcService::<Query, Mutation, Subscription>::convert_request(req, expected);

		let gql_resp = schema.execute(gql_req).await;
		if let Some(error) = check.error() {
			return Err(error);
		}

		let grpc_resp =
			GraphQLGrpcService::<Query, Mutation, Subscription>::convert_response(gql_resp);

		Ok(Response::new(grpc_resp))
	})
}

#[cfg(feature = "graphql-grpc")]
#[allow(clippy::type_complexity)] // Erased 'static future type matches tonic::async_trait's expanded GraphQlService streaming return type without lifetime bounds.
fn execute_subscription_graphql<Query, Mutation, Subscription>(
	schema: Arc<Schema<Query, Mutation, Subscription>>,
	request: Request<GraphQlRequest>,
) -> Pin<
	Box<
		dyn std::future::Future<
				Output = Result<
					Response<Pin<Box<dyn Stream<Item = Result<SubscriptionEvent, Status>> + Send>>>,
					Status,
				>,
			> + Send
			+ 'static,
	>,
>
where
	Query: async_graphql::ObjectType + 'static,
	Mutation: async_graphql::ObjectType + 'static,
	Subscription: async_graphql::SubscriptionType + 'static,
{
	Box::pin(async move {
		let req = request.into_inner();
		let (gql_req, check) = GraphQLGrpcService::<Query, Mutation, Subscription>::convert_request(
			req,
			OperationType::Subscription,
		);

		// Convert to gRPC stream
		let output_stream = async_stream::stream! {
			// Execute subscription inside the stream to avoid lifetime issues
			let mut stream = schema.execute_stream(gql_req);

			let mut event_id = 0u64;
			while let Some(resp) = stream.next().await {
				if let Some(error) = check.error() {
					yield Err(error);
					return;
				}
				event_id += 1;

				let grpc_resp = GraphQlResponse {
					data: if matches!(resp.data, async_graphql::Value::Null) {
						None
					} else {
						Some(resp.data.to_string())
					},
					errors: resp.errors.into_iter().map(|err| {
						// Convert locations
						let locations = err
							.locations
							.into_iter()
							.map(|loc| reinhardt_grpc::proto::graphql::GraphQlLocation {
								line: loc.line as i32,
								column: loc.column as i32,
							})
							.collect();

						// Convert path
						let path = err
							.path
							.into_iter()
							.map(|segment| {
								let seg = match segment {
									async_graphql::PathSegment::Field(f) => {
										reinhardt_grpc::proto::graphql::path_segment::Segment::Field(
											f.to_string(),
										)
									}
									async_graphql::PathSegment::Index(i) => {
										reinhardt_grpc::proto::graphql::path_segment::Segment::Index(
											i as i32,
										)
									}
								};
								reinhardt_grpc::proto::graphql::PathSegment { segment: Some(seg) }
							})
							.collect();

						// Convert extensions
						let extensions = if err.extensions.is_some()
							&& let Ok(ext_str) = serde_json::to_string(&err.extensions) {
								Some(ext_str)
							} else {
								None
							};

						reinhardt_grpc::proto::graphql::GraphQlError {
							message: err.message,
							locations,
							path,
							extensions,
						}
					}).collect(),
					extensions: if !resp.extensions.is_empty() {
						serde_json::to_string(&resp.extensions).ok()
					} else {
						None
					},
				};

				let event = SubscriptionEvent {
					id: event_id.to_string(),
					event_type: "data".to_string(),
					payload: Some(grpc_resp),
					timestamp: Some(reinhardt_grpc::proto::common::Timestamp {
						seconds: chrono::Utc::now().timestamp(),
						nanos: 0,
					}),
				};

				yield Ok(event);
			}
		};

		Ok(Response::new(Box::pin(output_stream)
			as Pin<
				Box<dyn Stream<Item = Result<SubscriptionEvent, Status>> + Send>,
			>))
	})
}

#[cfg(feature = "graphql-grpc")]
impl<Query, Mutation, Subscription> GraphQlService
	for GraphQLGrpcService<Query, Mutation, Subscription>
where
	Query: async_graphql::ObjectType + 'static,
	Mutation: async_graphql::ObjectType + 'static,
	Subscription: async_graphql::SubscriptionType + 'static,
{
	/// Execute a GraphQL Query operation
	#[allow(clippy::needless_lifetimes, clippy::type_complexity)] // Matches tonic::async_trait's expanded GraphQlService signature while isolating coroutine obligation checks in a 'static helper.
	fn execute_query<'life0, 'async_trait>(
		&'life0 self,
		request: Request<GraphQlRequest>,
	) -> Pin<
		Box<
			dyn std::future::Future<Output = Result<Response<GraphQlResponse>, Status>>
				+ Send
				+ 'async_trait,
		>,
	>
	where
		'life0: 'async_trait,
		Self: 'async_trait,
	{
		execute_unary_graphql(Arc::clone(&self.schema), request, OperationType::Query)
	}

	/// Execute a GraphQL Mutation operation
	#[allow(clippy::needless_lifetimes, clippy::type_complexity)] // Matches tonic::async_trait's expanded GraphQlService signature while isolating coroutine obligation checks in a 'static helper.
	fn execute_mutation<'life0, 'async_trait>(
		&'life0 self,
		request: Request<GraphQlRequest>,
	) -> Pin<
		Box<
			dyn std::future::Future<Output = Result<Response<GraphQlResponse>, Status>>
				+ Send
				+ 'async_trait,
		>,
	>
	where
		'life0: 'async_trait,
		Self: 'async_trait,
	{
		execute_unary_graphql(Arc::clone(&self.schema), request, OperationType::Mutation)
	}

	/// Execute a GraphQL Subscription operation (server streaming)
	type ExecuteSubscriptionStream =
		Pin<Box<dyn Stream<Item = Result<SubscriptionEvent, Status>> + Send>>;

	#[allow(clippy::needless_lifetimes, clippy::type_complexity)] // Matches tonic::async_trait's expanded GraphQlService signature while isolating coroutine obligation checks in a 'static helper.
	fn execute_subscription<'life0, 'async_trait>(
		&'life0 self,
		request: Request<GraphQlRequest>,
	) -> Pin<
		Box<
			dyn std::future::Future<
					Output = Result<Response<Self::ExecuteSubscriptionStream>, Status>,
				> + Send
				+ 'async_trait,
		>,
	>
	where
		'life0: 'async_trait,
		Self: 'async_trait,
	{
		execute_subscription_graphql(Arc::clone(&self.schema), request)
	}
}
