# Shared JNI entry points and the verifier are resolved by their original names.
-keep class dev.narrafork.connector.CoreBindings { native <methods>; }
-keep class org.rustls.platformverifier.** { *; }

# GeckoView ships its required JNI/reflection consumer rules in the official AAR.
# Keep the app's explicit component names stable for signature-protected control intents.
-keepnames class dev.narrafork.connector.EmbeddedBrowserActivity
-keepnames class dev.narrafork.connector.EmbeddedBrowserControlReceiver
