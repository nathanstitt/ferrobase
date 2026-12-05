import type { ViewProps } from 'react-native';
import type { DirectEventHandler, Double, Int32 } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
export type ChangeEvent = Readonly<{
  value: Double;
  revision: Int32;
  eventCount: Int32;
}>;
interface NativeProps extends ViewProps {
  title: string;
  value: Double;
  minimumValue: Double;
  maximumValue: Double;
  step: Double;
  disabled?: boolean;
  revision: Int32;
  acknowledgedEvent: Int32;
  onControlChange?: DirectEventHandler<ChangeEvent>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'OneLinuxStepper';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneLinuxStepper",
  directEventTypes: {
    topControlChange: {
      registrationName: "onControlChange"
    }
  },
  validAttributes: {
    title: true,
    value: true,
    minimumValue: true,
    maximumValue: true,
    step: true,
    disabled: true,
    revision: true,
    acknowledgedEvent: true,
    ...ConditionallyIgnoredEventHandlers({
      onControlChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
