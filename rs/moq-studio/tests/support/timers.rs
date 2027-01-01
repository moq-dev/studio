//! Reject test-dependent timers inside production functions. Test-only items
//! can still inject a clock or duration through the production API.
use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{Attribute, Ident, Item};

#[test]
fn production_timers_are_not_test_dependent() {
	let mut files = Vec::new();
	for entry in std::fs::read_dir(super::repository_root().join("rs")).unwrap() {
		let src = entry.unwrap().path().join("src");
		if src.is_dir() {
			super::collect_rust(&src, &mut files);
		}
	}
	assert!(!files.is_empty());
	for path in files {
		let source = std::fs::read_to_string(&path).unwrap();
		if source.contains("cfg") && source.contains("test") {
			let file = syn::parse_file(&source).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
			let mut scan = Scan::default();
			scan.visit_file(&file);
			if let Some(timer) = scan.timer {
				panic!("{}: test-dependent {timer} in production code", path.display());
			}
		}
	}
}

fn test_only(attrs: &[Attribute]) -> bool {
	attrs.iter().any(|attr| {
		attr.path().segments.last().is_some_and(|s| s.ident == "test")
			|| (attr.path().is_ident("cfg") && attr.parse_args::<Ident>().is_ok_and(|id| id == "test"))
	})
}

#[derive(Default)]
struct Scan {
	in_body: bool,
	guarded: bool,
	timer: Option<String>,
}

// syn visits attributes before their node's children. Restore the parent's
// guard at each boundary so a test hook cannot taint the next statement.
macro_rules! scoped {
	($method:ident, $node:ty) => {
		fn $method(&mut self, node: &$node) {
			let guarded = self.guarded;
			visit::$method(self, node);
			self.guarded = guarded;
		}
	};
}

impl Visit<'_> for Scan {
	fn visit_item(&mut self, item: &Item) {
		match item {
			Item::Mod(m) if m.ident == "test" || m.ident == "tests" || test_only(&m.attrs) => {}
			Item::Impl(i) if test_only(&i.attrs) => {}
			Item::Fn(f) if test_only(&f.attrs) => {}
			_ => visit::visit_item(self, item),
		}
	}

	fn visit_impl_item_fn(&mut self, f: &syn::ImplItemFn) {
		if !test_only(&f.attrs) {
			visit::visit_impl_item_fn(self, f);
		}
	}

	fn visit_block(&mut self, block: &syn::Block) {
		let outer = self.in_body;
		self.in_body = true;
		visit::visit_block(self, block);
		self.in_body = outer;
	}

	scoped!(visit_stmt, syn::Stmt);
	scoped!(visit_expr, syn::Expr);
	scoped!(visit_arm, syn::Arm);
	scoped!(visit_field_value, syn::FieldValue);
	scoped!(visit_field_pat, syn::FieldPat);

	fn visit_attribute(&mut self, attr: &Attribute) {
		if self.in_body && attr.path().is_ident("cfg") {
			self.guarded |= contains_ident(attr.meta.require_list().unwrap().tokens.clone(), &|id| id == "test");
		}
	}

	fn visit_ident(&mut self, ident: &Ident) {
		if self.guarded && is_timer(ident) {
			self.timer = Some(ident.to_string());
		}
	}

	fn visit_token_stream(&mut self, stream: &TokenStream) {
		if self.guarded && contains_ident(stream.clone(), &is_timer) {
			self.timer = Some("timer in macro".into());
		}
	}
}

fn is_timer(id: &Ident) -> bool {
	matches!(
		id.to_string().as_str(),
		"Duration" | "sleep" | "sleep_until" | "timeout" | "timeout_at" | "interval" | "interval_at" | "clamp"
	)
}

fn contains_ident(tokens: TokenStream, check: &impl Fn(&Ident) -> bool) -> bool {
	tokens.into_iter().any(|token| match token {
		TokenTree::Ident(id) => check(&id),
		TokenTree::Group(g) => contains_ident(g.stream(), check),
		_ => false,
	})
}

#[test]
fn only_inline_timer_overrides_fail() {
	let violates = |source| {
		let mut scan = Scan::default();
		scan.visit_file(&syn::parse_file(source).unwrap());
		scan.timer.is_some()
	};
	assert!(violates("fn run() { #[cfg(test)] let t = Duration::ZERO; }"));
	assert!(violates(
		"impl A { fn run() { #[cfg(not(test))] { clock::sleep(t); } } }"
	));
	assert!(violates(
		"fn run() { match a { #[cfg(test)] A => t.clamp(x, y), _ => t } }"
	));
	assert!(violates("fn run() { #[cfg(test)] trace!(timeout(t)); }"));
	assert!(violates(
		"async fn run() { #[cfg(not(test))] kio::clock::sleep_until(due).await; }"
	));
	assert!(!violates(
		r#"
		impl A {
			#[cfg(test)]
			fn inject(&mut self) { self.timer = interval(t); }
			fn run() {
				#[cfg(test)] log("sleep");
				clock::sleep(Duration::from_secs(1));
			}
		}
		mod tests { fn run() { #[cfg(test)] timeout(t); } }
		"#
	));
}
