use super::fixtures::JAVAC_VERBOSE_FIXTURE;
use super::*;

// go: internal/tokensaver/jvm_build_filter_test.go::TestJvmBuildFilterJavacKeepsErrorPayload
#[test]
fn javac_keeps_error_payload() {
    let got = tool_result(
        "javac -d /app/out com/example/Foo.java",
        JAVAC_VERBOSE_FIXTURE,
    );
    for want in [
        "com/example/Foo.java:4: error: cannot find symbol",
        "        int c = missing + a + b;",
        "                ^",
        "  symbol:   variable missing",
        "  location: class Foo",
        "com/example/Bar.java:6: warning: [removal] stop() in Thread has been deprecated and marked for removal",
        "        t.stop();",
        "         ^",
        "1 error",
        "1 warning",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [
        "[loading ",
        "[parsing started",
        "[checking ",
        "[total 328ms]",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(JAVAC_VERBOSE_FIXTURE));
}

// go: internal/tokensaver/jvm_build_filter_test.go::TestJvmBuildFilterMavenKeepsErrorPayload
#[test]
fn maven_keeps_error_payload() {
    let input = "[INFO] Scanning for projects...\n[INFO] \n[INFO] ---------------< com.example:app >----------------\n[INFO] Building app 1.0-SNAPSHOT\n[INFO] --------------------------------[ jar ]---------------------------------\n[INFO] \n[INFO] --- maven-compiler-plugin:3.11.0:compile (default-compile) @ app ---\n[INFO] Compiling 3 source files with javac [debug parameters release 17] to /app/target/classes\n[INFO] Downloading from central: https://repo.maven.apache.org/maven2/org/example/dep/1.0/dep-1.0.pom\n[INFO] Downloaded from central: https://repo.maven.apache.org/maven2/org/example/dep/1.0/dep-1.0.pom (2.1 kB at 1.2 MB/s)\n[ERROR] /app/src/main/java/com/example/Foo.java:[12,5] cannot find symbol\n[ERROR]   symbol:   method foo()\n[ERROR]   location: class com.example.Bar\n[ERROR] Failed to execute goal org.apache.maven.plugins:maven-compiler-plugin:3.11.0:compile (default-compile) on project app: Compilation failure\n[ERROR] -> [Help 1]\n[ERROR] \n[ERROR] For more information about the errors and possible solutions, please read the following articles:\n[ERROR] http://cwiki.apache.org/confluence/display/MAVEN/MojoFailureException\n[INFO] BUILD FAILURE\n[INFO] ------------------------------------------------------------------------\n[INFO] Total time:  1.234 s\n[INFO] Finished at: 2026-12-15T05:00:00Z\n[INFO] ------------------------------------------------------------------------\n";
    let got = tool_result("mvn compile", input);
    for want in [
        "[ERROR] /app/src/main/java/com/example/Foo.java:[12,5] cannot find symbol",
        "[ERROR]   symbol:   method foo()",
        "[ERROR]   location: class com.example.Bar",
        "[ERROR] Failed to execute goal org.apache.maven.plugins:maven-compiler-plugin:3.11.0:compile (default-compile) on project app: Compilation failure",
        "[INFO] BUILD FAILURE",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [
        "Scanning for projects",
        "--- maven-compiler-plugin",
        "Downloading from",
        "---------------",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(input));
}

// go: internal/tokensaver/jvm_build_filter_test.go::TestJvmBuildFilterMavenSuccessKeepsBuildStatus
#[test]
fn maven_success_keeps_build_status() {
    let input = "[INFO] Scanning for projects...\n[INFO] ---------------< com.example:app >----------------\n[INFO] Building app 1.0-SNAPSHOT\n[INFO] --------------------------------[ jar ]---------------------------------\n[INFO] --- maven-compiler-plugin:3.11.0:compile (default-compile) @ app ---\n[INFO] Compiling 3 source files with javac [debug parameters release 17] to /app/target/classes\n[INFO] Nothing to compile - all classes are freshly compiled\n[INFO] BUILD SUCCESS\n[INFO] ------------------------------------------------------------------------\n[INFO] Total time:  2.345 s\n[INFO] Finished at: 2026-12-15T05:00:00Z\n";
    let got = tool_result("mvn package", input);
    for want in ["[INFO] BUILD SUCCESS", "[INFO] Total time:  2.345 s"] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [
        "Scanning for projects",
        "--- maven-compiler-plugin",
        "Nothing to compile",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
}

// go: internal/tokensaver/jvm_build_filter_test.go::TestJvmBuildFilterNoOpOnJavaProgramOutput
#[test]
fn no_op_on_java_program_output() {
    let mut input = String::from("server ready on :8443\n");
    for i in 0..12 {
        input.push_str(&format!("handled request {i} ok\n"));
    }
    assert_eq!(
        tool_result("java -cp /app/out com.example.Main", &input),
        input
    );
}
