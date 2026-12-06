import type { ViewProps } from 'react-native';
import type { DirectEventHandler, Double, Int32 } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
export type ChangeEvent = Readonly<{
  value: Double;
  revision: Int32;
  eventCount: Int32;
}>;
type SlidingEvent = Readonly<{
  value: Double;
  revision: Int32;
}>;
interface NativeProps extends ViewProps {
  value: Double;
  minimumValue: Double;
  maximumValue: Double;
  step: Double;
  disabled?: boolean;
  revision: Int32;
  acknowledgedEvent: Int32;
  onControlChange?: DirectEventHandler<ChangeEvent>;
  onSlidingStart?: DirectEventHandler<SlidingEvent>;
  onSlidingComplete?: DirectEventHandler<SlidingEvent>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'OneLinuxSlider';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneLinuxSlider",
  directEventTypes: {
    topControlChange: {
      registrationName: "onControlChange"
    },
    topSlidingStart: {
      registrationName: "onSlidingStart"
    },
    topSlidingComplete: {
      registrationName: "onSlidingComplete"
    }
  },
  validAttributes: {
    value: true,
    minimumValue: true,
    maximumValue: true,
    step: true,
    disabled: true,
    revision: true,
    acknowledgedEvent: true,
    ...ConditionallyIgnoredEventHandlers({
      onControlChange: true,
      onSlidingStart: true,
      onSlidingComplete: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
