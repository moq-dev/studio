//! Producer-only room controls. Only the response that mints a link carries it.

use super::*;
use crate::engine::{CommandResult, guests::Action};

pub(super) fn routes() -> Router<ServerState> {
	Router::new()
		// The literal path takes precedence over {name} even on DELETE.
		.route("/guests/invite", post(invite).delete(remove_invite))
		.route("/guests/{name}", axum::routing::delete(remove))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InviteRequest {
	name: String,
}

async fn invite(State(state): State<ServerState>, Input(request): Input<InviteRequest>) -> Result<Response, ApiError> {
	let name = request.name.trim().to_owned();
	let result = state
		.engine
		.dispatch(Command::Guest(Action::Invite(name.clone())))
		.await
		.map_err(ApiError::bad_request)?;
	let CommandResult::Invite(invite, snapshot) = result else {
		return Err(ApiError::internal("expected a guest invite"));
	};
	let expires = invite
		.expires
		.saturating_duration_since(kio::clock::Wall::UNIX_EPOCH)
		.as_secs();
	Ok((
		[(header::CACHE_CONTROL, "no-store")],
		Json(serde_json::json!({
			"generation": snapshot.show.guests[&name].generation,
			"name": name,
			"link": invite.link.as_str(),
			"expires": expires,
		})),
	)
		.into_response())
}

async fn remove_invite(state: State<ServerState>) -> Result<Json<ApiState>, ApiError> {
	remove(state, Path("invite".into())).await
}

async fn remove(State(state): State<ServerState>, Path(name): Path<String>) -> Result<Json<ApiState>, ApiError> {
	let result = state
		.engine
		.dispatch(Command::Guest(Action::Remove(name)))
		.await
		.map_err(ApiError::bad_request)?;
	let snapshot = command_snapshot(result)?;
	Ok(Json(ApiState::from_snapshot(&snapshot)))
}
