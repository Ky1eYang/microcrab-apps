/// Masked-only rendering helpers for Vault secret surrogates.
///
/// The server's default client prompt asks models to reference a Vault secret
/// surrogate as a Markdown link `[<label>](secret:mc_vault_kind_<8hex>)`,
/// and to write the bare `mc_vault_kind_<8hex>` token inside code. Mobile
/// renders both as a masked chip (label or kind only). Revealing the plaintext
/// (MCV1 cipher-box decryption with the caller key) is intentionally not
/// implemented on mobile yet.
library;

/// `mc_vault_kind_<8hex>`; kind = `[a-z][a-z0-9]{1,7}` (same as web).
final RegExp kVaultSurrogatePattern = RegExp(r'mc_vault_[a-z][a-z0-9]{1,7}_[0-9a-f]{8}');

final RegExp _surrogateExact = RegExp(r'^mc_vault_([a-z][a-z0-9]{1,7})_[0-9a-f]{8}$');

/// Mirrors web SECRET_DESTINATION_PATTERN for surrogate links.
final RegExp _secretDestination = RegExp(
  r'^secret:(?:\/\/)?(mc_vault_[a-z][a-z0-9]{1,7}_[0-9a-f]{8}|\{\{secret:[A-Za-z0-9_.-]{1,128}\}\})$',
);

/// Bare tokens in prose: surrogates and `{{secret:<name>}}` placeholders.
final RegExp kBareSecretTokenPattern = RegExp(
  r'mc_vault_[a-z][a-z0-9]{1,7}_[0-9a-f]{8}|\{\{secret:[A-Za-z0-9_.-]{1,128}\}\}',
);

/// Returns the secret token referenced by a link destination, or null.
String? parseSecretDestination(String? href) {
  if (href == null) return null;
  var destination = href.trim();
  // The Markdown parser percent-encodes destination characters, including the
  // braces in secret:{{secret:NAME}}.
  if (destination.startsWith('secret:') && destination.contains('%')) {
    try {
      destination = Uri.decodeComponent(destination);
    } on ArgumentError {
      return null;
    } on FormatException {
      return null;
    }
  }
  final m = _secretDestination.firstMatch(destination);
  return m?.group(1);
}

/// Kind segment of a surrogate (key in mc_vault_key_a1b2c3d4), or null.
String? vaultSurrogateKind(String token) => _surrogateExact.firstMatch(token)?.group(1);

/// Human label for a masked chip.
///
/// Prefers [label] (the link text) unless it is empty or just repeats the
/// token; otherwise falls back to "Secret · kind", then "secret".
String maskedSecretLabel(String token, {String? label}) {
  final trimmed = label?.trim() ?? '';
  if (trimmed.isNotEmpty && trimmed != token && !kBareSecretTokenPattern.hasMatch(trimmed)) {
    return trimmed;
  }
  final kind = vaultSurrogateKind(token);
  if (kind != null) return 'Secret · $kind';
  final placeholder = RegExp(r'^\{\{secret:([A-Za-z0-9_.-]{1,128})\}\}$').firstMatch(token);
  if (placeholder != null) return placeholder.group(1)!;
  return 'secret';
}
