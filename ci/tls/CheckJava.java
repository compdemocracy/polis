import java.io.*;
import java.nio.file.*;
import java.security.*;
import java.security.cert.*;
import java.util.*;

// PKIX path validation, without a TLS EKU requirement: code-signing
// intermediates must fail because no trusted path exists, not wrong usage.
//
// A JDK may also list affected objects in its own lib/security/blocked.certs
// (Temurin 17.0.21.1 lists all sixteen). Its validator then refuses them even
// with the old roots supplied, so the stale-store acceptance cannot run for
// those objects. For each listed object the check instead requires: the
// object's signature verifies against one of the old roots (the stale path
// exists), and the validator refuses it under the old roots AND the final
// store with the blocklist's error. Unlisted objects keep the original
// acceptance and NO_TRUST_ANCHOR checks. Either way, every object is refused.
class CheckJava {
    static final String BLOCKED_PREFIX = "Untrusted certificate";

    static Collection<X509Certificate> certs(Path file) throws Exception {
        try (InputStream in = Files.newInputStream(file)) {
            var result = new ArrayList<X509Certificate>();
            for (var cert : CertificateFactory.getInstance("X.509").generateCertificates(in))
                result.add((X509Certificate) cert);
            return result;
        }
    }
    static String sha256(X509Certificate cert) throws Exception {
        return HexFormat.of().withUpperCase().formatHex(MessageDigest.getInstance("SHA-256").digest(cert.getEncoded()));
    }
    // The JDK's compiled certificate blocklist; empty when the file is absent.
    static Set<String> jdkBlocked() throws Exception {
        var file = Path.of(System.getProperty("java.home"), "lib/security/blocked.certs");
        var result = new HashSet<String>();
        if (!Files.exists(file)) return result;
        var lines = Files.readAllLines(file);
        if (lines.isEmpty() || !lines.get(0).trim().equals("Algorithm=SHA-256"))
            throw new AssertionError("unexpected blocked.certs format: " + file);
        for (var line : lines.subList(1, lines.size()))
            if (!line.isBlank()) result.add(line.trim().toUpperCase(Locale.ROOT));
        return result;
    }
    static boolean signedByOldRoot(X509Certificate cert, Collection<X509Certificate> roots) {
        for (var root : roots) {
            if (!root.getSubjectX500Principal().equals(cert.getIssuerX500Principal())) continue;
            try {
                cert.verify(root.getPublicKey());
                return true;
            } catch (GeneralSecurityException error) {
                // try the next root with the same name
            }
        }
        return false;
    }
    static PKIXParameters params(X509Certificate cert, Set<TrustAnchor> roots) throws Exception {
        var params = new PKIXParameters(roots);
        params.setRevocationEnabled(false);
        // Use a fixed point in this object's validity interval, independent of
        // wall clock; trust-anchor validity is not checked by PKIX validation.
        params.setDate(new Date(cert.getNotBefore().getTime() + 86400000L));
        return params;
    }
    // Returns null when the validator accepted, otherwise its refusal.
    static CertPathValidatorException validate(X509Certificate cert, Set<TrustAnchor> roots) throws Exception {
        var path = CertificateFactory.getInstance("X.509").generateCertPath(List.of(cert));
        try {
            CertPathValidator.getInstance("PKIX").validate(path, params(cert, roots));
            return null;
        } catch (CertPathValidatorException error) {
            return error;
        }
    }
    static boolean blocklistRefusal(CertPathValidatorException error) {
        return error != null && error.getMessage() != null && error.getMessage().startsWith(BLOCKED_PREFIX);
    }
    public static void main(String[] args) throws Exception {
        var objects = certs(Path.of("/audit/fixtures/affected-intermediates.pem"));
        if (objects.size() != 16) throw new AssertionError("expected sixteen objects");
        var oldRoots = certs(Path.of("/audit/fixtures/affected-roots.pem"));
        var old = new HashSet<TrustAnchor>();
        for (var cert : oldRoots) old.add(new TrustAnchor(cert, null));
        var store = KeyStore.getInstance(KeyStore.getDefaultType());
        try (InputStream in = Files.newInputStream(Path.of(System.getProperty("java.home"), "lib/security/cacerts"))) {
            store.load(in, "changeit".toCharArray());
        }
        var current = new HashSet<TrustAnchor>();
        var aliases = store.aliases();
        while (aliases.hasMoreElements()) current.add(new TrustAnchor((X509Certificate) store.getCertificate(aliases.nextElement()), null));
        if (current.size() < 50) throw new AssertionError("unexpectedly small Java store");
        var blocked = jdkBlocked();
        int accepted = 0, listed = 0;
        for (var cert : objects) {
            var name = cert.getSubjectX500Principal() + " serial " + cert.getSerialNumber().toString(16);
            var stale = validate(cert, old);
            var now = validate(cert, current);
            if (blocked.contains(sha256(cert))) {
                if (!signedByOldRoot(cert, oldRoots))
                    throw new AssertionError("listed object is not signed by an old root: " + name);
                if (!blocklistRefusal(stale))
                    throw new AssertionError("JDK blocklist did not refuse with old roots: " + name, stale);
                if (now == null)
                    throw new AssertionError("affected object still trusted: " + name);
                if (!blocklistRefusal(now) && now.getReason() != PKIXReason.NO_TRUST_ANCHOR) throw now;
                listed++;
            } else {
                if (stale != null) throw stale;
                if (now == null)
                    throw new AssertionError("affected object still trusted: " + name);
                if (now.getReason() != PKIXReason.NO_TRUST_ANCHOR) throw now;
                accepted++;
            }
        }
        System.out.println("PASS Java native PKIX: " + accepted + "/16 stale-store acceptances, "
            + listed + "/16 refused by the JDK blocklist with old roots (each signed by an old root), "
            + "16/16 distrust refusals");
    }
}
