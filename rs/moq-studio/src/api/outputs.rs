//! Authenticated controls for live destinations and the local program recorder.

use super::*;
use crate::destinations::{Change, Patch};
use crate::engine::ExtensionCommand;

pub(super) fn router() -> Router<ServerState> {
	Router::new()
		.route("/destinations", post(add))
		.route("/destinations/{id}", patch(update).delete(remove))
		.route("/recording/start", post(start))
		.route("/recording/stop", post(stop))
}

async fn dispatch(state: ServerState, command: ExtensionCommand) -> Result<Json<ApiState>, ApiError> {
	let result = state
		.engine
		.dispatch(Command::Extension(command))
		.await
		.map_err(ApiError::destination)?;
	let snapshot = command_snapshot(result)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}

async fn add(State(state): State<ServerState>, Input(patch): Input<Patch>) -> Result<Json<ApiState>, ApiError> {
	dispatch(state, ExtensionCommand::Egress(Change::Add(patch))).await
}

async fn update(
	State(state): State<ServerState>,
	Path(id): Path<String>,
	Input(patch): Input<Patch>,
) -> Result<Json<ApiState>, ApiError> {
	dispatch(state, ExtensionCommand::Egress(Change::Update(id, patch))).await
}

async fn remove(State(state): State<ServerState>, Path(id): Path<String>) -> Result<Json<ApiState>, ApiError> {
	dispatch(state, ExtensionCommand::Egress(Change::Remove(id))).await
}

async fn start(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let result = state
		.engine
		.dispatch(Command::Extension(ExtensionCommand::StartRecording))
		.await
		.map_err(ApiError::recording)?;
	let snapshot = command_snapshot(result)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}

async fn stop(State(state): State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	let result = state
		.engine
		.dispatch(Command::Extension(ExtensionCommand::StopRecording))
		.await
		.map_err(ApiError::recording)?;
	let snapshot = command_snapshot(result)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
