# The JNI entry points in both shipped libraries are resolved by class and method name.
-keep class dev.narrafork.connector.CoreBindings { native <methods>; }
# Invoked reflectively by the Rust verifier on its worker threads.
-keep class org.rustls.platformverifier.** { *; }
