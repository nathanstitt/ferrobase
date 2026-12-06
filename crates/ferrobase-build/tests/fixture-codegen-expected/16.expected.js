import type { ViewProps } from 'react-native';
import type { DirectEventHandler, Double, Int32 } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
export type ChangeEvent = Readonly<{
  value: Double;
  revision: Int32;
  eventCount: Int32;
}>;
interface NativeProps extends ViewProps {
  labels: ReadonlyArray<string>;
  value: Double;
  disabled?: boolean;
  revision: Int32;
  acknowledgedEvent: Int32;
  onControlChange?: DirectEventHandler<ChangeEvent>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'OneLinuxSegmentedControl';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneLinuxSegmentedControl",
  directEventTypes: {
    topControlChange: {
      registrationName: "onControlChange"
    }
  },
  validAttributes: {
    labels: true,
    value: true,
    disabled: true,
    revision: true,
    acknowledgedEvent: true,
    ...ConditionallyIgnoredEventHandlers({
      onControlChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
