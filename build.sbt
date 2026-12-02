// Standalone EventTrace build, pinned to Chipyard's toolchains: Chisel 6 by default, Chisel 7 with USE_CHISEL7,
// matching Chipyard's own build.sbt.
val useChisel7 = sys.env.contains("USE_CHISEL7")
val chiselVersion = if (useChisel7) "7.13.0" else "6.7.0"

ThisBuild / scalaVersion := (if (useChisel7) "2.13.18" else "2.13.16")
ThisBuild / organization := "edu.berkeley.cs"

lazy val chiselSettings = Seq(
  libraryDependencies += "org.chipsalliance" %% "chisel" % chiselVersion,
  addCompilerPlugin("org.chipsalliance" % "chisel-plugin" % chiselVersion cross CrossVersion.full),
  scalacOptions ++= Seq("-deprecation", "-feature", "-unchecked", "-language:reflectiveCalls")
)

lazy val eventtrace = (project in file("rtl/chisel"))
  .settings(chiselSettings)
  .settings(libraryDependencies += "com.lihaoyi" %% "sourcecode" % "0.3.1")

// The library's tests, in rtl/chisel/test/: designs it must reject, and fixtures for the runtime's violation checks.
lazy val tests = (project in file("rtl/chisel/test"))
  .dependsOn(eventtrace)
  .settings(chiselSettings)
  .settings(Compile / scalaSource := baseDirectory.value)

lazy val stage0 = (project in file("rtl/examples/stage0"))
  .dependsOn(eventtrace)
  .settings(chiselSettings)

lazy val stage1 = (project in file("rtl/examples/stage1"))
  .dependsOn(eventtrace)
  .settings(chiselSettings)

lazy val objects = (project in file("rtl/examples/objects"))
  .dependsOn(eventtrace)
  .settings(chiselSettings)

lazy val collections = (project in file("rtl/examples/collections"))
  .dependsOn(eventtrace)
  .settings(chiselSettings)

lazy val structures = (project in file("rtl/examples/structures"))
  .dependsOn(eventtrace)
  .settings(chiselSettings)
