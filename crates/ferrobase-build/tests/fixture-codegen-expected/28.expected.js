import type * as React from 'react';
import type { HostComponent, ViewProps } from 'react-native';
import type { DirectEventHandler, Double, WithDefault } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
import codegenNativeCommands from 'react-native/Libraries/Utilities/codegenNativeCommands';
interface NativeProps extends ViewProps {
  entryId: string;
  developmentURL?: string;
  bootstrapState: string;
  scrollEnabled?: WithDefault<boolean, true>;
  onDocumentStart?: DirectEventHandler<Readonly<{
    epoch: string;
    revision: Double;
  }>>;
  onMessage?: DirectEventHandler<Readonly<{
    message: string;
  }>>;
  onLoad?: DirectEventHandler<Readonly<{
    epoch: string;
  }>>;
  onError?: DirectEventHandler<Readonly<{
    epoch: string;
    message: string;
    code: string;
  }>>;
  onProcessTerminated?: DirectEventHandler<Readonly<{
    epoch: string;
  }>>;
}
interface NativeCommands {
  post(viewRef: React.ElementRef<HostComponent<NativeProps>>, message: string): void;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'OneDOMHost';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneDOMHost",
  directEventTypes: {
    topDocumentStart: {
      registrationName: "onDocumentStart"
    },
    topMessage: {
      registrationName: "onMessage"
    },
    topLoad: {
      registrationName: "onLoad"
    },
    topError: {
      registrationName: "onError"
    },
    topProcessTerminated: {
      registrationName: "onProcessTerminated"
    }
  },
  validAttributes: {
    entryId: true,
    developmentURL: true,
    bootstrapState: true,
    scrollEnabled: true,
    ...ConditionallyIgnoredEventHandlers({
      onDocumentStart: true,
      onMessage: true,
      onLoad: true,
      onError: true,
      onProcessTerminated: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  post(ref, message) {
    dispatchCommand(ref, "post", [message]);
  }
};
