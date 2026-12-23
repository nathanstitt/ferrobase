require 'json'

package = JSON.parse(File.read(File.join(__dir__, 'package.json')))

Pod::Spec.new do |s|
  s.name         = 'FerrobaseNative'
  s.version      = package['version']
  s.summary      = package['description']
  s.license      = package['license']
  s.author       = 'Ferrobase'
  s.homepage     = 'https://github.com/nathanstitt/ferrobase'
  s.platforms    = { :ios => min_ios_version_supported }
  s.source       = { :git => 'https://github.com/nathanstitt/ferrobase.git' }

  # The Swift code of each module. Nitrogen adds its generated files (add_nitrogen_files).
  s.source_files = ['ios/**/*.{swift}']

  # Written by nitrogen; it adds the NitroModules dependency, the generated sources and the C++ interop settings.
  load 'nitrogen/generated/ios/FerrobaseNative+autolinking.rb'
  add_nitrogen_files(s)

  s.dependency 'React-jsi'
  s.dependency 'React-callinvoker'
  install_modules_dependencies(s)
end
