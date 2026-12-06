import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { ProcessedColorValue } from '../../../../../Libraries/StyleSheet/processColor';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeCommands from '../../../../../Libraries/Utilities/codegenNativeCommands';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
import * as React from 'react';
type DebuggingOverlayNativeProps = Readonly<{
  ...ViewProps
}>;
export type DebuggingOverlayNativeComponentType = HostComponent<DebuggingOverlayNativeProps>;
export type TraceUpdate = {
  id: number,
  rectangle: ElementRectangle,
  color: ?ProcessedColorValue,
};
export type ElementRectangle = {
  x: number,
  y: number,
  width: number,
  height: number,
};
interface NativeCommands {
  -highlightTraceUpdates: (viewRef: React.ElementRef<DebuggingOverlayNativeComponentType>, updates: ReadonlyArray<TraceUpdate>) => void,
  -highlightElements: (viewRef: React.ElementRef<DebuggingOverlayNativeComponentType>, elements: ReadonlyArray<ElementRectangle>) => void,
  -clearElementsHighlights: (viewRef: React.ElementRef<DebuggingOverlayNativeComponentType>) => void,
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'DebuggingOverlay';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "DebuggingOverlay",
  validAttributes: {}
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  highlightTraceUpdates(ref, updates) {
    dispatchCommand(ref, "highlightTraceUpdates", [updates]);
  },
  highlightElements(ref, elements) {
    dispatchCommand(ref, "highlightElements", [elements]);
  },
  clearElementsHighlights(ref) {
    dispatchCommand(ref, "clearElementsHighlights", []);
  }
};
