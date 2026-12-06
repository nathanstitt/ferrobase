import type { ViewProps } from 'react-native';
import type { DirectEventHandler, Int32, WithDefault } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
export type ChangeEvent = Readonly<{
  selectedIndex: Int32;
  revision: Int32;
  eventCount: Int32;
}>;
interface NativeProps extends ViewProps {
  labels: ReadonlyArray<string>;
  selectedIndex: Int32;
  disabled?: boolean;
  controlRole?: WithDefault<'automatic' | 'tabs' | 'valueSelection', 'automatic'>;
  revision: Int32;
  acknowledgedEvent: Int32;
  onSelectedIndexChange?: DirectEventHandler<ChangeEvent>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'OneMacSegmentedControl';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneMacSegmentedControl",
  directEventTypes: {
    topSelectedIndexChange: {
      registrationName: "onSelectedIndexChange"
    }
  },
  validAttributes: {
    labels: true,
    selectedIndex: true,
    disabled: true,
    controlRole: true,
    revision: true,
    acknowledgedEvent: true,
    ...ConditionallyIgnoredEventHandlers({
      onSelectedIndexChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
