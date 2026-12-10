// Konsist rules over the Android sources (design §P2).
plugins {
    id("collie.jvm-test")
}

dependencies {
    testImplementation(libs.konsist)
    testImplementation(libs.junit)
}
