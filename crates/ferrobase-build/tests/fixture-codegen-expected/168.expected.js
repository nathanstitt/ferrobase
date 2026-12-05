import type { DirectEventHandler, Double } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
import type { ViewProps, HostComponent } from 'react-native';
export type Event = Readonly<{
  insets: Readonly<{
    top: Double;
    right: Double;
    bottom: Double;
    left: Double;
  }>;
  verticalCornerAdaptedInsets: Readonly<{
    top: Double;
    right: Double;
    bottom: Double;
    left: Double;
  }>;
  horizontalCornerAdaptedInsets: Readonly<{
    top: Double;
    right: Double;
    bottom: Double;
    left: Double;
  }>;
  frame: Readonly<{
    x: Double;
    y: Double;
    width: Double;
    height: Double;
  }>;
}>;
export interface NativeProps extends ViewProps {
  onInsetsChange?: DirectEventHandler<Event>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNCSafeAreaProvider';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNCSafeAreaProvider",
  directEventTypes: {
    topInsetsChange: {
      registrationName: "onInsetsChange"
    }
  },
  validAttributes: {
    ...ConditionallyIgnoredEventHandlers({
      onInsetsChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
